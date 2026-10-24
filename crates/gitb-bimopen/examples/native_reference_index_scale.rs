// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Synthetic maintained recognized-reference index qualification, not geometry.
#![recursion_limit = "256"]
mod reference_index_scale_support {
    pub mod fixture;
    pub mod oracle;
}
use gitb_bimopen::{
    AdapterLimits, Error, RecordKey,
    reference_index::IndexLimits,
    references::{ReferenceLimits, ReferenceParseLimits, ReferenceSource},
    repository::{
        ImportRequest, import_snapshot,
        session::{
            NativeBatch, NativeRecordChange, SessionLimits,
            indexed::{IndexedNativeSession, IndexedSessionLimits},
        },
    },
};
use gitb_core::{ContentId, ProjectId, Repository, TransactionId};
use reference_index_scale_support::{
    fixture::{self, State},
    oracle,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn timed<T>(
    stages: &mut BTreeMap<String, f64>,
    name: &str,
    n: u64,
    body: impl FnOnce() -> Result<T>,
) -> Result<T> {
    eprintln!("{}", json!({"phase":name,"saved_objects":n}));
    let start = Instant::now();
    let result = body();
    assert!(
        stages
            .insert(format!("{name}_ms"), start.elapsed().as_secs_f64() * 1000.0)
            .is_none()
    );
    result
}
fn scaled(n: u64, multiplier: u64, extra: u64) -> Result<usize> {
    Ok(usize::try_from(
        n.checked_mul(multiplier)
            .and_then(|v| v.checked_add(extra))
            .ok_or("configured limit overflow")?,
    )?)
}
fn limits(n: u64) -> Result<IndexedSessionLimits> {
    let adapter = AdapterLimits {
        max_records: scaled(n, 1, 4)?,
        max_record_bytes: fixture::RESOURCE_BYTES,
        max_total_bytes: scaled(n, 256, fixture::RESOURCE_BYTES as u64 + 4096)?,
        max_key_bytes: 4096,
        max_file_bytes: 8 << 30,
    };
    Ok(IndexedSessionLimits {
        session: SessionLimits {
            adapter,
            max_batch_changes: 16,
            max_batch_bytes: 4 << 20,
            max_preimage_bytes: 4 << 20,
            max_point_reads: 128,
            max_pending_batches: 32,
            max_pending_bytes: 256 << 20,
        },
        index: IndexLimits {
            references: ReferenceLimits {
                adapter,
                parser: ReferenceParseLimits {
                    max_nodes: n.checked_mul(2048).ok_or("parser node cap")?,
                    max_bytes: n.checked_mul(16384).ok_or("parser byte cap")?,
                    max_depth: 64,
                    max_work: n.checked_mul(16384).ok_or("parser work cap")?,
                },
                max_elements: usize::try_from(n)?,
                max_edges: usize::try_from(fixture::edges(n))?,
                max_staged_bytes: scaled(n, 512, 64 << 20)?,
                max_kind_bytes: 64,
                max_diagnostics: 0,
            },
            max_index_bytes: scaled(n, 2048, 1 << 30)?,
            max_update_bytes: 64 << 20,
            max_affected_edges: scaled(n, 4, 100)?,
            max_affected_observations: 1024,
            max_unsupported_observations: scaled(n, 1, 3)?,
            max_build_bytes: scaled(n, 8192, 4 << 30)?,
        },
    })
}
fn configuration(l: IndexedSessionLimits) -> Value {
    let a = l.session.adapter;
    let r = l.index.references;
    json!({"session":{"adapter":{"max_records":a.max_records,"max_record_bytes":a.max_record_bytes,
        "max_total_bytes":a.max_total_bytes,"max_key_bytes":a.max_key_bytes,"max_file_bytes":a.max_file_bytes},
        "max_batch_changes":l.session.max_batch_changes,"max_batch_bytes":l.session.max_batch_bytes,
        "max_preimage_bytes":l.session.max_preimage_bytes,"max_point_reads":l.session.max_point_reads,
        "max_pending_batches":l.session.max_pending_batches,"max_pending_bytes":l.session.max_pending_bytes},
        "index":{"references":{"adapter":{"max_records":r.adapter.max_records,"max_record_bytes":r.adapter.max_record_bytes,
        "max_total_bytes":r.adapter.max_total_bytes,"max_key_bytes":r.adapter.max_key_bytes,"max_file_bytes":r.adapter.max_file_bytes},
        "parser":{"max_nodes":r.parser.max_nodes,"max_bytes":r.parser.max_bytes,"max_depth":r.parser.max_depth,"max_work":r.parser.max_work},
        "max_elements":r.max_elements,"max_edges":r.max_edges,"max_staged_bytes":r.max_staged_bytes,
        "max_kind_bytes":r.max_kind_bytes,"max_diagnostics":r.max_diagnostics},
        "max_index_bytes":l.index.max_index_bytes,"max_update_bytes":l.index.max_update_bytes,
        "max_affected_edges":l.index.max_affected_edges,"max_affected_observations":l.index.max_affected_observations,
        "max_unsupported_observations":l.index.max_unsupported_observations,"max_build_bytes":l.index.max_build_bytes}})
}
fn witness(path: &Path) -> Result<ContentId> {
    Ok(ContentId::hash(&fs::read(
        path.join(".gitb-storage/witness.json"),
    )?))
}
fn unchanged(repo: &Repository, path: &Path, head: ContentId, before: ContentId) -> Result<()> {
    assert_eq!(repo.head("main")?, Some(head));
    assert_eq!(witness(path)?, before);
    Ok(())
}
fn tx(value: u8) -> TransactionId {
    TransactionId::from_bytes([value; 16])
}
fn change(
    session: &IndexedNativeSession<'_>,
    key: RecordKey,
    old: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
) -> Result<NativeRecordChange> {
    let prior = session.read_record(&key, fixture::RESOURCE_BYTES)?;
    assert_eq!(prior.as_ref().map(|v| v.value.as_slice()), old.as_deref());
    Ok(NativeRecordChange {
        key,
        expected_record: prior.map(|v| v.expected_record),
        replacement: new,
    })
}
fn batch(
    session: &IndexedNativeSession<'_>,
    n: u64,
    previous: State,
    next: State,
    transaction: TransactionId,
) -> Result<NativeBatch> {
    let changes = if next == State::Placement {
        vec![
            change(
                session,
                RecordKey::Element(1),
                Some(fixture::element(1, n, previous)),
                None,
            )?,
            change(
                session,
                RecordKey::View(1),
                None,
                Some(fixture::element(1, n, next)),
            )?,
        ]
    } else {
        let id = if next == State::OutgoingHost {
            fixture::first_opening(n)
        } else {
            1
        };
        let key = fixture::node_key(id, previous).ok_or("missing previous fixture key")?;
        vec![change(
            session,
            key,
            Some(fixture::element(id, n, previous)),
            fixture::node_key(id, next).map(|_| fixture::element(id, n, next)),
        )?]
    };
    let base = session.baseline();
    Ok(NativeBatch {
        projection: 1,
        native_version: 2,
        project: base.project,
        branch: "main".into(),
        expected_head: base.revision,
        transaction,
        message: format!("Synthetic reference index {}", next.label()),
        changes,
    })
}
fn check_state(
    stages: &mut BTreeMap<String, f64>,
    repo: &Repository,
    path: &Path,
    session: &IndexedNativeSession<'_>,
    n: u64,
    state: State,
    adapter: AdapterLimits,
) -> Result<Value> {
    let revision = session.baseline().revision;
    let before = witness(path)?;
    assert_eq!(repo.head("main")?, Some(revision));
    assert_eq!(session.index()?.summary().profile, 1);
    assert_eq!(
        session.index()?.summary().source,
        ReferenceSource::Revision {
            project: repo.project(),
            revision,
        }
    );
    let graph = timed(
        stages,
        &format!("{}_index_oracle", state.label()),
        n,
        || oracle::verify_index(session.index()?, n, state),
    )?;
    let payload = timed(
        stages,
        &format!("{}_payload_oracle", state.label()),
        n,
        || oracle::verify_payload(repo, revision, n, state, adapter),
    )?;
    unchanged(repo, path, revision, before)?;
    assert_eq!(payload["revision"], json!(revision));
    assert_eq!(payload["project"], json!(repo.project()));
    assert_eq!(
        payload["root"],
        json!(
            repo.bounded_revision(revision)?
                .root
                .ok_or("missing state root")?
        )
    );
    Ok(
        json!({"state":state,"revision":revision,"summary":session.index()?.summary(),
        "root":payload["root"],"index_oracle":graph,"payload_oracle":payload,"witness":before,"read_only":true}),
    )
}
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let n: u64 = args
        .next()
        .ok_or("provide one even saved-object count in 12..=10000000")?
        .parse()?;
    if args.next().is_some() || !(12..=10_000_000).contains(&n) || !n.is_multiple_of(2) {
        return Err("provide exactly one even saved-object count in 12..=10000000".into());
    }
    let configured = limits(n)?;
    let mut stages = BTreeMap::new();
    let mut builder = tempfile::Builder::new();
    builder.prefix("native-reference-index-scale-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir()?;
    let path = directory.path().join("repository");
    let snapshot = timed(&mut stages, "fixture", n, || Ok(fixture::snapshot(n)))?;
    let mut repository = timed(&mut stages, "repository_create", n, || {
        Ok(Repository::create(&path, ProjectId::from_bytes([221; 16]))?)
    })?;
    let imported = timed(&mut stages, "native_import", n, || {
        Ok(import_snapshot(
            &mut repository,
            &snapshot,
            &ImportRequest {
                branch: "main".into(),
                transaction: tx(222),
                expected_head: None,
                message: "Synthetic recognized-reference model".into(),
            },
            configured.session.adapter,
        )?)
    })?;
    let initial = imported.revision.ok_or("missing imported revision")?;
    let receipt = imported
        .receipt
        .as_ref()
        .ok_or("missing imported receipt")?;
    assert!(!imported.unchanged && !receipt.replayed);
    assert_eq!(imported.changed_records, usize::try_from(n + 4)?);
    assert_eq!(receipt.stats.objects_inserted, 2 * n + 11);
    let initial_revision = repository.bounded_revision(initial)?;
    assert_eq!(initial_revision.parent, None);
    assert_eq!(initial_revision.transaction, tx(222));
    let initial_witness = witness(&path)?;
    timed(&mut stages, "fixture_drop", n, || {
        drop(snapshot);
        Ok(())
    })?;

    let default_probe = timed(&mut stages, "default_open_probe", n, || {
        let result = IndexedNativeSession::open(
            &repository,
            "main".into(),
            initial,
            IndexedSessionLimits::default(),
        );
        let result = match result {
            Ok(session) => {
                let summary = serde_json::to_value(session.index()?.summary())?;
                drop(session);
                json!({"completed":true,"summary":summary,"partial_success":false})
            }
            Err(Error::Limit(label)) => {
                json!({"completed":false,"error_family":"adapter_limit","label":label,"partial_success":false})
            }
            Err(Error::Core(gitb_core::Error::Limit(label))) => {
                json!({"completed":false,"error_family":"core_limit","label":label,"partial_success":false})
            }
            Err(error) => return Err(error.into()),
        };
        unchanged(&repository, &path, initial, initial_witness)?;
        Ok(result)
    })?;
    let mut narrow = configured;
    narrow.index.max_affected_edges = 0;
    let probe = timed(&mut stages, "quota_indexed_open", n, || {
        Ok(IndexedNativeSession::open(
            &repository,
            "main".into(),
            initial,
            narrow,
        )?)
    })?;
    let probe_summary = serde_json::to_value(probe.index()?.summary())?;
    let probe_pending = probe.pending()?;
    let request = timed(&mut stages, "quota_preview", n, || {
        batch(&probe, n, State::Baseline, State::WrongKind, tx(230))
    })?;
    let quota_error = timed(&mut stages, "quota_prepare", n, || {
        match probe.prepare(request) {
            Err(Error::Limit("reference index affected edges")) => {
                Ok("reference index affected edges")
            }
            Err(error) => Err(error.into()),
            Ok(_) => Err("zero affected-edge cap unexpectedly succeeded".into()),
        }
    })?;
    assert_eq!(
        serde_json::to_value(probe.index()?.summary())?,
        probe_summary
    );
    assert_eq!(probe.baseline().revision, initial);
    assert_eq!(probe.pending()?, probe_pending);
    unchanged(&repository, &path, initial, initial_witness)?;
    timed(&mut stages, "quota_drop", n, || {
        drop(probe);
        Ok(())
    })?;
    let quota_probe = json!({"configuration":configuration(narrow),"label":quota_error,"partial_success":false,
        "state":"baseline","attempted_element_kind":"DraftingView","head":initial,"witness":initial_witness,
        "summary_unchanged":true,"pending_unchanged":true,"cursor_unchanged":true,"head_witness_unchanged":true});

    let mut session = timed(&mut stages, "main_indexed_open", n, || {
        Ok(IndexedNativeSession::open(
            &repository,
            "main".into(),
            initial,
            configured,
        )?)
    })?;
    let mut states = vec![check_state(
        &mut stages,
        &repository,
        &path,
        &session,
        n,
        State::Baseline,
        configured.session.adapter,
    )?];
    let mut updates = Vec::new();
    let mut first = None;
    let mut original_first = None;
    let mut previous = State::Baseline;
    let mut parent = initial;
    for (i, state) in State::ALL.into_iter().skip(1).enumerate() {
        let transaction = tx(223 + u8::try_from(i)?);
        let request = timed(
            &mut stages,
            &format!("{}_preview", state.label()),
            n,
            || batch(&session, n, previous, state, transaction),
        )?;
        let prepared = timed(
            &mut stages,
            &format!("{}_prepare", state.label()),
            n,
            || Ok(session.prepare(request)?),
        )?;
        assert_eq!(prepared.expected_head(), parent);
        assert_eq!(prepared.transaction(), transaction);
        assert_eq!(
            prepared.index_work().parsed_records,
            usize::from(state != State::Deleted)
        );
        if matches!(state, State::HotRaw | State::Placement) {
            assert_eq!(prepared.index_work().edge_visits, 0);
        }
        if matches!(state, State::WrongKind | State::Deleted) {
            assert_eq!(
                prepared.index_work().edge_visits,
                usize::try_from(2 * fixture::walls(n))?
            );
        }
        let committed = timed(&mut stages, &format!("{}_commit", state.label()), n, || {
            Ok(session.commit(&prepared)?)
        })?;
        assert!(!committed.receipt.replayed);
        assert_eq!(session.baseline().revision, committed.receipt.revision);
        assert_eq!(
            committed.changed_records,
            if state == State::Placement { 2 } else { 1 }
        );
        let revision = repository.bounded_revision(committed.receipt.revision)?;
        assert_eq!(revision.parent, Some(parent));
        assert_eq!(revision.transaction, transaction);
        assert_eq!(
            revision.message,
            format!("Synthetic reference index {}", state.label())
        );
        updates.push(json!({"state":state,"parent":parent,"transaction":transaction,
            "declared_records":prepared.declared_records(),"native_work":prepared.work(),"index_work":prepared.index_work(),
            "preview_ms":stages[&format!("{}_preview_ms",state.label())],
            "prepare_ms":stages[&format!("{}_prepare_ms",state.label())],
            "commit_ms":stages[&format!("{}_commit_ms",state.label())],"receipt":committed,"revision":revision}));
        parent = session.baseline().revision;
        states.push(check_state(
            &mut stages,
            &repository,
            &path,
            &session,
            n,
            state,
            configured.session.adapter,
        )?);
        if i == 0 {
            original_first = Some(committed.receipt.revision);
            first = Some(prepared);
        } else {
            drop(prepared);
        }
        previous = state;
    }
    let first = first.ok_or("missing held initial prepared update")?;
    let latest_summary = serde_json::to_value(session.index()?.summary())?;
    let before = witness(&path)?;
    let pending_before = session.pending()?;
    let late_retry = timed(&mut stages, "late_retry", n, || Ok(session.commit(&first)?))?;
    assert!(late_retry.receipt.replayed);
    assert_eq!(Some(late_retry.receipt.revision), original_first);
    assert_eq!(late_retry.session_revision, parent);
    assert_eq!(session.baseline().revision, parent);
    assert_eq!(session.pending()?, pending_before);
    assert_eq!(
        serde_json::to_value(session.index()?.summary())?,
        latest_summary
    );
    unchanged(&repository, &path, parent, before)?;
    assert_eq!(late_retry.receipt.stats.objects_inserted, 0);
    drop(first);
    let pending_final = session.pending()?;
    assert_eq!((pending_final.batches, pending_final.bytes), (0, 0));
    let final_root = repository.bounded_revision(parent)?.root;
    timed(&mut stages, "main_drop", n, || {
        drop(session);
        Ok(())
    })?;
    unchanged(&repository, &path, parent, before)?;
    println!(
        "{}",
        json!({"workload":"recognized-native-reference-index-scale-v1","saved_objects":n,
        "walls":fixture::walls(n),"openings":fixture::walls(n),"recognized_edges":fixture::edges(n),"resource_bytes":fixture::RESOURCE_BYTES,
        "configuration":configuration(configured),"default_configuration":configuration(IndexedSessionLimits::default()),
        "stages":stages,"initial_import":imported,"initial_revision":initial_revision,"initial_root":initial_revision.root,
        "default_open_probe":default_probe,"quota_probe":quota_probe,"states":states,"updates":updates,
        "late_retry":{"result":late_retry,"latest_revision":parent,"latest_root":final_root,"witness":before,
        "pending_before":pending_before,"pending_final":pending_final,"index_head_cursor_witness_unchanged":true},
        "checks":{"all_six_complete_index_oracles":true,"all_six_complete_streaming_payload_oracles":true,
        "all_reverse_ids_checked_each_state":true,"five_actual_unique_transactions":true,"same_kind_and_placement_no_incoming_visits":true,
        "actual_kind_and_delete_full_fanout":true,"six_linear_model_revisions_checked":true,"late_exact_retry_no_rewind":true,
        "default_probe_read_only":true,"zero_affected_edges_refusal_read_only":true,"pending_released":true},
        "scope":{"complete_reference_coverage":false,"semantically_validated":false,"one_index_graph_at_a_time":true,
        "opening":"each indexed open performs one complete pinned native traversal with provisional reference-index construction; native validation and reference parsing remain separate; a new handle does not mean cold OS caches",
        "timing":"five separate preparations and protected commits; all complete index/reverse/payload oracles and previews are outside those timers; earlier oracles warm later edits",
        "memory":"whole-process RSS includes initial fixture/import, native caches, sequential default/quota/main openings, index, held prepared token/reservations and full streaming oracles; configured logical caps are not RSS bounds",
        "payload_evidence":"exact finite expected raw key/value membership and complete cardinality; modular row-hash sum is diagnostic and not an authentication proof",
        "history":"known six model revisions/parents and exact retained first receipt; no separate final all-history maintenance, backup, recovery or network qualification"}})
    );
    Ok(())
}
