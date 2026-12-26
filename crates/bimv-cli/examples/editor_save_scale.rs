// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Measures a real supervised editor connection with synthetic in-memory batches.

use bimv_core::{
    ContentId, Limits, ProjectId, Repository, TransactionId,
    adapter::{
        AdapterDeclaration, AdapterDescriptor, Clock, IdentityKind, NeverCancelled,
        OperationContext, OperationLimits, ReconstructionKind, RecordAddress, RecordAddressRef,
        RecordBatch, RecordChange, RecordRef, RecordSink, ReferenceCoverage, codec,
        native::{ImportModel, StagedRecordSave, stream_revision_records},
        projection::ProjectionReader,
    },
};
use bimv_editor_client::{
    EditOpening, EditRecovery, EditSession, EditTarget, EditorClient, ProjectionExport,
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::BufReader,
    path::Path,
    process::{ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Client = EditorClient<ChildStdout, ChildStdin>;
const NAMESPACE: &[u8] = b"elements";
const BATCH_SIZES: [usize; 3] = [1, 100, 1_000];
const ROUNDS: usize = 12;

struct MeasureClock(Instant);
impl Clock for MeasureClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

fn fixture_declaration(project: ProjectId) -> AdapterDeclaration {
    AdapterDeclaration {
        project,
        lineage: b"bimv-editor-scale-v1".to_vec(),
        descriptor: AdapterDescriptor {
            adapter_id: "it.bimopen.versions.synthetic-editor-scale".into(),
            implementation_version: "1".into(),
            contract_version: 1,
            projection_version: 1,
            payload_read_version: 1,
            payload_write_version: 1,
            identity: IdentityKind::PermanentBirth,
            identity_scheme: "synthetic-sequence-v1".into(),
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
    }
}

fn row<'a>(key: &'a [u8], value: &'a [u8]) -> RecordRef<'a> {
    RecordRef {
        address: RecordAddressRef {
            namespace: NAMESPACE,
            key,
        },
        value,
    }
}

fn limits(records: usize) -> OperationLimits {
    OperationLimits {
        max_records: records.saturating_mul(4).saturating_add(32),
        max_record_bytes: records.saturating_mul(512),
        max_input_bytes: records.saturating_mul(512),
        max_output_bytes: records.saturating_mul(512),
        max_work: records.saturating_mul(4_096),
        max_staging_bytes: usize::try_from(8_u64 << 30).unwrap_or(usize::MAX),
        max_duration: Duration::from_secs(3_600),
        ..OperationLimits::default()
    }
}

fn seed(
    path: &Path,
    declaration: &AdapterDeclaration,
    count: usize,
) -> Result<(EditTarget, ContentId)> {
    let mut repo = Repository::create(path, declaration.project)?;
    repo.set_limits(Limits {
        max_changes: count + 1,
        max_commit_bytes: count * 128,
        ..Limits::default()
    })?;
    let clock = MeasureClock(Instant::now());
    let mut cx = OperationContext::new(limits(count), &clock, &NeverCancelled)?;
    let mut staged = StagedRecordSave::new(path, count * 64, count, &cx)?;
    for ordinal in 0..count as u64 {
        let bytes = ordinal.to_be_bytes();
        staged.record(row(&bytes, &bytes), &mut cx)?;
    }
    let target = EditTarget {
        project: repo.project(),
        replica: repo.physical_replica_id()?,
        branch: "main".into(),
    };
    let receipt = staged.import(
        &repo,
        &ImportModel {
            branch: &target.branch,
            transaction: TransactionId::from_bytes([0; 16]),
            declaration,
            message: "Import synthetic editor baseline",
        },
        &mut cx,
    )?;
    Ok((target, receipt.revision))
}

fn use_editor<T>(
    binary: &Path,
    path: &Path,
    target: &EditTarget,
    count: usize,
    projection_outbox: Option<&Path>,
    action: impl FnOnce(&mut Client) -> Result<T>,
) -> Result<(T, f64)> {
    let arguments = limits(count);
    let start = Instant::now();
    let mut command = Command::new(binary);
    command
        .arg("serve-stdio")
        .arg(path)
        .args([
            "--project",
            &target.project.to_string(),
            "--edit-branch",
            &target.branch,
        ])
        .args(["--baseline-records", &count.to_string()])
        .args(["--baseline-bytes", &arguments.max_record_bytes.to_string()])
        .args([
            "--baseline-input-bytes",
            &arguments.max_input_bytes.to_string(),
        ])
        .args(["--baseline-work", &arguments.max_work.to_string()])
        .args([
            "--baseline-seconds",
            &arguments.max_duration.as_secs().to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if let Some(outbox) = projection_outbox {
        command.arg("--projection-outbox").arg(outbox);
    }
    let mut process = command.spawn()?;
    let result = (|| {
        let mut client = EditorClient::connect(
            process.stdout.take().ok_or("missing child stdout")?,
            process.stdin.take().ok_or("missing child stdin")?,
            target.clone(),
        )?;
        let connect = start.elapsed().as_secs_f64();
        let value = action(&mut client)?;
        client.shutdown()?;
        Ok::<_, Box<dyn std::error::Error>>((value, connect))
    })();
    let status = process.wait()?;
    let value = result?;
    if !status.success() {
        return Err(format!("editor exited with {status}").into());
    }
    Ok(value)
}

#[derive(Serialize)]
struct Sample {
    records: usize,
    prepare_seconds: f64,
    commit_seconds: f64,
    acknowledgement_seconds: f64,
    discard_seconds: f64,
}

#[derive(Serialize)]
struct BackgroundOpening {
    start_seconds: f64,
    cancel_seconds: f64,
    head_seconds: Vec<f64>,
    poll_seconds: Vec<f64>,
}

fn open_background(
    client: &mut Client,
    initial: ContentId,
) -> Result<(EditSession, f64, BackgroundOpening)> {
    if !client.background_open_edit_available() {
        return Err("editor does not advertise background opening".into());
    }
    let job = client.start_open_edit(initial)?;
    thread::sleep(Duration::from_millis(50));
    let cancelled = Instant::now();
    client.cancel_open_edit(job)?;
    loop {
        match client.poll_open_edit(job)? {
            EditOpening::Cancelling => thread::sleep(Duration::from_millis(5)),
            EditOpening::Cancelled => break,
            state => return Err(format!("unexpected cancellation state: {state:?}").into()),
        }
    }
    let cancel_seconds = cancelled.elapsed().as_secs_f64();

    let started = Instant::now();
    let job = client.start_open_edit(initial)?;
    let mut sample = BackgroundOpening {
        start_seconds: started.elapsed().as_secs_f64(),
        cancel_seconds,
        head_seconds: Vec::new(),
        poll_seconds: Vec::new(),
    };
    loop {
        let start = Instant::now();
        assert_eq!(client.head()?, Some(initial));
        let head_seconds = start.elapsed().as_secs_f64();
        let start = Instant::now();
        match client.poll_open_edit(job)? {
            EditOpening::Running => {
                sample.head_seconds.push(head_seconds);
                sample.poll_seconds.push(start.elapsed().as_secs_f64());
                thread::sleep(Duration::from_millis(10));
            }
            EditOpening::Opened { session } => {
                return Ok((session, started.elapsed().as_secs_f64(), sample));
            }
            state => return Err(format!("unexpected opening state: {state:?}").into()),
        }
    }
}

#[derive(Serialize, Default)]
struct BackgroundRecovery {
    sync_miss_seconds: Vec<f64>,
    background_miss_seconds: Vec<f64>,
    start_seconds: Vec<f64>,
    cancel_seconds: Vec<f64>,
    head_seconds: Vec<f64>,
    poll_seconds: Vec<f64>,
    verified_records: Vec<usize>,
}

fn measure_background_recovery(
    client: &mut Client,
    edited: &Edited,
    count: usize,
) -> Result<BackgroundRecovery> {
    let mut batch = edited.first_batch.clone();
    batch.transaction = TransactionId::from_bytes([254; 16]);
    assert!(client.background_recover_edit_available());
    let mut sample = BackgroundRecovery::default();
    for pair in 0..3 {
        let job = client.start_recover_edit(&batch)?;
        thread::sleep(Duration::from_millis(50));
        let cancelled = Instant::now();
        client.cancel_recover_edit(job)?;
        loop {
            match client.poll_recover_edit(job)?.state {
                EditRecovery::Cancelling => thread::sleep(Duration::from_millis(5)),
                EditRecovery::Cancelled => break,
                state => return Err(format!("unexpected cancellation state: {state:?}").into()),
            }
        }
        sample
            .cancel_seconds
            .push(cancelled.elapsed().as_secs_f64());
        for background in [pair % 2 != 0, pair % 2 == 0] {
            let start = Instant::now();
            if !background {
                assert!(client.recover_edit(&batch)?.receipt.is_none());
                sample.sync_miss_seconds.push(start.elapsed().as_secs_f64());
                continue;
            }
            let job = client.start_recover_edit(&batch)?;
            sample.start_seconds.push(start.elapsed().as_secs_f64());
            loop {
                let request = Instant::now();
                assert_eq!(client.head()?, Some(edited.last_revision));
                let head = request.elapsed().as_secs_f64();
                let request = Instant::now();
                let progress = client.poll_recover_edit(job)?;
                match progress.state {
                    EditRecovery::Running => {
                        sample.head_seconds.push(head);
                        sample.poll_seconds.push(request.elapsed().as_secs_f64());
                        thread::sleep(Duration::from_millis(10));
                    }
                    EditRecovery::Recovered(recovery) => {
                        assert!(recovery.receipt.is_none() && !recovery.semantically_validated);
                        assert_eq!(progress.verified_records, count);
                        sample
                            .background_miss_seconds
                            .push(start.elapsed().as_secs_f64());
                        sample.verified_records.push(progress.verified_records);
                        break;
                    }
                    state => return Err(format!("unexpected recovery state: {state:?}").into()),
                }
            }
        }
    }
    Ok(sample)
}

struct Edited {
    open_seconds: f64,
    background_open: Option<BackgroundOpening>,
    samples: Vec<Sample>,
    first_batch: RecordBatch,
    first_revision: ContentId,
    last_revision: ContentId,
    modified: BTreeSet<u64>,
}

fn save_batches(
    client: &mut Client,
    target: &EditTarget,
    count: usize,
    initial: ContentId,
    use_background: bool,
) -> Result<Edited> {
    let (session, open_seconds, background_open) = if use_background {
        let (session, seconds, sample) = open_background(client, initial)?;
        (session, seconds, Some(sample))
    } else {
        let started = Instant::now();
        let session = client.open_edit(initial)?;
        (session, started.elapsed().as_secs_f64(), None)
    };
    assert_eq!(session.records, count);
    let mut base = initial;
    let mut samples = Vec::new();
    let mut modified = BTreeSet::new();
    let mut first = None;
    let mut ordinal = 0;
    let mut transaction = 0_u128;
    let clock = MeasureClock(Instant::now());
    let mut cx = OperationContext::new(limits(count), &clock, &NeverCancelled)?;
    for round in 0..ROUNDS {
        for offset in 0..BATCH_SIZES.len() {
            let size = BATCH_SIZES[(round + offset) % BATCH_SIZES.len()];
            let mut changes = Vec::with_capacity(size);
            for _ in 0..size {
                // The multiplier is coprime to each supported fixture size.
                let index = ordinal * 7_919 % count as u64;
                ordinal += 1;
                assert!(modified.insert(index));
                let key = index.to_be_bytes();
                let prior = codec::encode_record(row(&key, &key), &mut cx)?;
                changes.push(RecordChange {
                    address: RecordAddress {
                        namespace: NAMESPACE.to_vec(),
                        key: key.to_vec(),
                    },
                    expected_blob: Some(Repository::blob_id(&prior)),
                    value: Some((index ^ 1).to_be_bytes().to_vec()),
                });
            }
            transaction += 1;
            let batch = RecordBatch {
                project: target.project,
                branch: target.branch.clone(),
                base,
                declaration: session.declaration,
                transaction: TransactionId::from_bytes(transaction.to_be_bytes()),
                changes,
                message: format!("Save synthetic batch {transaction}"),
            };
            let start = Instant::now();
            client.prepare_edit(&batch)?;
            let prepared = Instant::now();
            let committed = client.commit_edit()?;
            let acknowledged = Instant::now();
            assert!(!committed.receipt.replayed && !committed.semantically_validated);
            assert_eq!(committed.receipt.durability, "local-durable");
            assert_eq!(committed.session.records, count);
            assert_eq!(committed.session.declaration, session.declaration);
            assert_eq!(committed.session.revision, committed.receipt.revision);
            base = committed.receipt.revision;
            if first.is_none() {
                first = Some((batch, base));
            }
            client.discard_edit()?;
            samples.push(Sample {
                records: size,
                prepare_seconds: prepared.duration_since(start).as_secs_f64(),
                commit_seconds: acknowledged.duration_since(prepared).as_secs_f64(),
                acknowledgement_seconds: acknowledged.duration_since(start).as_secs_f64(),
                discard_seconds: acknowledged.elapsed().as_secs_f64(),
            });
        }
    }
    let (first_batch, first_revision) = first.ok_or("missing first acknowledgement")?;
    Ok(Edited {
        open_seconds,
        background_open,
        samples,
        first_batch,
        first_revision,
        last_revision: base,
        modified,
    })
}

#[derive(Serialize)]
struct SelectionSample {
    records: usize,
    comparison_seconds: f64,
    read_seconds: f64,
}

fn sample_selection(
    client: &mut Client,
    initial: ContentId,
    edited: &Edited,
    count: usize,
) -> Result<Vec<SelectionSample>> {
    let clock = MeasureClock(Instant::now());
    let mut cx = OperationContext::new(limits(count), &clock, &NeverCancelled)?;
    let modified = *edited
        .modified
        .first()
        .ok_or("no modified fixture record")?;
    let key = modified.to_be_bytes();
    let changed = codec::record_id(row(&key, &key).address, &mut cx)?;
    let before = codec::encode_record(row(&key, &key), &mut cx)?;
    let after = codec::encode_record(row(&key, &(modified ^ 1).to_be_bytes()), &mut cx)?;
    let mut samples = Vec::new();
    let mut ordinal = 0_u64;
    for round in 0..ROUNDS {
        for size in [[32, 256], [256, 32]][round % 2] {
            let mut selected = vec![modified];
            while selected.len() < size {
                let index = ordinal * 104_729 % count as u64;
                ordinal += 1;
                if !edited.modified.contains(&index) {
                    selected.push(index);
                }
            }
            let ids = selected
                .iter()
                .map(|index| codec::record_id(row(&index.to_be_bytes(), &[]).address, &mut cx))
                .collect::<bimv_core::Result<Vec<_>>>()?;
            let start = Instant::now();
            let changes = client.compare_overlay_selection(
                initial,
                edited.last_revision,
                edited.first_batch.declaration,
                &ids,
            )?;
            let comparison_seconds = start.elapsed().as_secs_f64();
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].element, changed);
            assert_eq!(changes[0].before, Some(Repository::blob_id(&before)));
            assert_eq!(changes[0].after, Some(Repository::blob_id(&after)));

            let start = Instant::now();
            let page = client.read_values(edited.last_revision, &ids)?;
            let read_seconds = start.elapsed().as_secs_f64();
            assert_eq!(page.next_index, None);
            assert_eq!(page.values.len(), size);
            for (record, index) in page.values.iter().zip(selected) {
                let key = index.to_be_bytes();
                let value = if index == modified { index ^ 1 } else { index };
                let expected = codec::encode_record(row(&key, &value.to_be_bytes()), &mut cx)?;
                assert_eq!(record.value.as_deref(), Some(expected.as_slice()));
            }
            samples.push(SelectionSample {
                records: size,
                comparison_seconds,
                read_seconds,
            });
        }
    }
    Ok(samples)
}

struct ExactRows<'a> {
    count: usize,
    modified: &'a BTreeSet<u64>,
    verified: usize,
    seen: Option<Vec<bool>>,
}
impl RecordSink for ExactRows<'_> {
    fn record(
        &mut self,
        record: RecordRef<'_>,
        _: &mut OperationContext<'_>,
    ) -> bimv_core::Result<()> {
        assert_eq!(record.address.namespace, NAMESPACE);
        let index = u64::from_be_bytes(record.address.key.try_into().expect("eight-byte key"));
        assert!(index < self.count as u64);
        if let Some(seen) = &mut self.seen {
            let item = &mut seen[index as usize];
            assert!(!*item);
            *item = true;
        }
        let expected = if self.modified.contains(&index) {
            index ^ 1
        } else {
            index
        };
        assert_eq!(record.value, expected.to_be_bytes());
        self.verified += 1;
        Ok(())
    }
}

#[derive(Serialize)]
struct ProjectionMeasurement {
    synchronous_seconds: f64,
    background_seconds: f64,
    cancellation_seconds: f64,
    bytes: usize,
    verified_records: usize,
    verify_seconds: f64,
    head_seconds: Vec<f64>,
    poll_seconds: Vec<f64>,
}

fn measure_projection(
    client: &mut Client,
    directory: &Path,
    target: &EditTarget,
    edited: &Edited,
    count: usize,
) -> Result<ProjectionMeasurement> {
    let revision = edited.last_revision;
    let declaration = edited.first_batch.declaration;
    let start = Instant::now();
    let synchronous = client.export_projection(revision, declaration)?;
    let synchronous_seconds = start.elapsed().as_secs_f64();
    let path = directory.join(&synchronous.file);
    fs::remove_file(&path)?;

    let job = client.start_projection_export(revision, declaration)?;
    thread::sleep(Duration::from_millis(50));
    let cancelled = Instant::now();
    client.cancel_projection_export(job)?;
    loop {
        match client.poll_projection_export(job)?.state {
            ProjectionExport::Cancelling => thread::sleep(Duration::from_millis(5)),
            ProjectionExport::Cancelled => break,
            state => {
                return Err(format!("unexpected projection cancellation state: {state:?}").into());
            }
        }
    }
    let cancellation_seconds = cancelled.elapsed().as_secs_f64();
    assert!(fs::read_dir(directory)?.next().is_none());

    let start = Instant::now();
    let job = client.start_projection_export(revision, declaration)?;
    let mut head_seconds = Vec::new();
    let mut poll_seconds = Vec::new();
    let exported = loop {
        let request = Instant::now();
        assert_eq!(client.head()?, Some(revision));
        let head = request.elapsed().as_secs_f64();
        let request = Instant::now();
        let reply = client.poll_projection_export(job)?;
        match reply.state {
            ProjectionExport::Running => {
                head_seconds.push(head);
                poll_seconds.push(request.elapsed().as_secs_f64());
                thread::sleep(Duration::from_millis(10));
            }
            ProjectionExport::Exported { projection } => {
                assert_eq!(reply.verified_records, count);
                break projection;
            }
            state => return Err(format!("unexpected projection export state: {state:?}").into()),
        }
    };
    let background_seconds = start.elapsed().as_secs_f64();
    assert_eq!(exported, synchronous);

    let start = Instant::now();
    let clock = MeasureClock(start);
    let mut cx = OperationContext::new(limits(count), &clock, &NeverCancelled)?;
    let mut rows = ExactRows {
        count,
        modified: &edited.modified,
        verified: 0,
        seen: Some(vec![false; count]),
    };
    ProjectionReader::open(
        BufReader::new(File::open(&path)?),
        target.project,
        count,
        cx.limits().max_input_bytes,
        Some(exported.expectation()),
        &mut cx,
    )?
    .visit(&mut rows, &mut cx)?;
    assert_eq!(rows.verified, count);
    assert!(rows.seen.as_ref().unwrap().iter().all(|seen| *seen));
    let verify_seconds = start.elapsed().as_secs_f64();
    Ok(ProjectionMeasurement {
        synchronous_seconds,
        background_seconds,
        cancellation_seconds,
        bytes: exported.bytes,
        verified_records: rows.verified,
        verify_seconds,
        head_seconds,
        poll_seconds,
    })
}

fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let binary = arguments.next().ok_or("expected path to bimv CLI")?;
    let count: usize = arguments
        .next()
        .ok_or("expected record count")?
        .to_str()
        .ok_or("invalid record count")?
        .parse()?;
    let mode = arguments.next();
    let use_background = mode
        .as_deref()
        .is_some_and(|mode| mode == "--background-open");
    let measure_recovery = mode
        .as_deref()
        .is_some_and(|mode| mode == "--background-recover");
    let measure_export = mode
        .as_deref()
        .is_some_and(|mode| mode == "--projection-export");
    if (mode.is_some() && !use_background && !measure_recovery && !measure_export)
        || arguments.next().is_some()
        || !matches!(count, 100_000 | 500_000 | 1_000_000 | 10_000_000)
    {
        return Err(
            "usage: editor_save_scale BIMV {100000|500000|1000000|10000000} [--background-open|--background-recover|--projection-export]"
                .into(),
        );
    }
    let binary = Path::new(&binary);
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("repository");
    let outbox = temporary.path().join("projection-outbox");
    if measure_export {
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let mut builder = builder;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&outbox)?;
    }
    let projection_outbox = measure_export.then_some(outbox.as_path());
    let declaration = fixture_declaration(ProjectId::from_bytes([8; 16]));
    eprintln!("phase=initial_import records={count}");
    let start = Instant::now();
    let (target, initial) = seed(&path, &declaration, count)?;
    let initial_seconds = start.elapsed().as_secs_f64();
    eprintln!("phase=editor_save records={count}");
    let (edited, connect_seconds) = use_editor(binary, &path, &target, count, None, |client| {
        save_batches(client, &target, count, initial, use_background)
    })?;
    let ((recovery_seconds, selection_samples, background_recovery, projection), reconnect_seconds) =
        use_editor(binary, &path, &target, count, projection_outbox, |client| {
            let start = Instant::now();
            let recovered = client.recover_edit(&edited.first_batch)?;
            let seconds = start.elapsed().as_secs_f64();
            let receipt = recovered.receipt.ok_or("missing retained first receipt")?;
            assert!(receipt.replayed && !recovered.semantically_validated);
            assert_eq!(receipt.revision, edited.first_revision);
            assert_eq!(client.head()?, Some(edited.last_revision));
            let selection = sample_selection(client, initial, &edited, count)?;
            let background = measure_recovery
                .then(|| measure_background_recovery(client, &edited, count))
                .transpose()?;
            let projection = projection_outbox
                .map(|outbox| measure_projection(client, outbox, &target, &edited, count))
                .transpose()?;
            Ok((seconds, selection, background, projection))
        })?;
    eprintln!("phase=verify_exact_rows records={count}");
    let start = Instant::now();
    let repo = Repository::open(&path)?;
    let mut rows = ExactRows {
        count,
        modified: &edited.modified,
        verified: 0,
        seen: None,
    };
    let clock = MeasureClock(Instant::now());
    let mut cx = OperationContext::new(limits(count), &clock, &NeverCancelled)?;
    stream_revision_records(
        &repo,
        edited.last_revision,
        &declaration.descriptor,
        &mut rows,
        &mut cx,
    )?;
    assert_eq!(rows.verified, count);
    assert_eq!(repo.head(&target.branch)?, Some(edited.last_revision));
    let verification_seconds = start.elapsed().as_secs_f64();
    println!(
        "{}",
        json!({
            "records": count,
            "payload_bytes_per_record": 8,
            "initial_import_seconds": initial_seconds,
            "connect_seconds": connect_seconds,
            "open_edit_seconds": edited.open_seconds,
            "background_open": edited.background_open,
            "background_recovery": background_recovery,
            "projection_export": projection,
            "samples": edited.samples,
            "selection_samples": selection_samples,
            "reconnect_seconds": reconnect_seconds,
            "recover_first_receipt_seconds": recovery_seconds,
            "verification_seconds": verification_seconds,
            "exact_rows_verified": rows.verified,
            "modified_rows": edited.modified.len(),
            "initial_revision": initial,
            "historical_revision": edited.first_revision,
            "final_revision": edited.last_revision,
            "baseline_limits": {
                "records": count, "record_bytes": limits(count).max_record_bytes,
                "input_bytes": limits(count).max_input_bytes, "work": limits(count).max_work,
                "seconds": limits(count).max_duration.as_secs()
            },
        })
    );
    Ok(())
}
