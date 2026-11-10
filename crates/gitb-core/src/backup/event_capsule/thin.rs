// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An event capsule with the union of shared revision closures omitted.
use super::*;
use crate::{
    DeltaBaseOffer, MAX_DELTA_BASE_CANDIDATES, merge_store::NativeGraph,
    replica_delta::search_limits, revision_graph::maximal_roots,
};
use std::io::{Seek, SeekFrom};

pub(super) const SINGLE_MAGIC: &[u8; 8] = b"GBEVTD01";
pub(super) const MULTIPLE_MAGIC: &[u8; 8] = b"GBEVTD02";
type Index<'a> = redb::Table<'a, &'static [u8], &'static [u8]>;

#[derive(Clone, Debug, Serialize)]
pub struct RefEventDeltaReport {
    pub project: ProjectId,
    pub snapshot: ContentId,
    pub complete_snapshot: ContentId,
    pub event: ContentId,
    /// The single base, or the first canonical base when several are required.
    pub base: ContentId,
    /// Complete required base list for a multiple-base artifact.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<ContentId>,
    pub bytes: u64,
    pub objects: u64,
    pub receipts: u64,
}

pub(super) struct Header {
    pub(super) project: ProjectId,
    bases: Vec<ContentId>,
    complete_snapshot: ContentId,
    pub(super) event: ContentId,
    pub(super) objects: u64,
    pub(super) receipts: u64,
}
impl Header {
    pub(super) fn read(input: &mut Decoder<impl Read>) -> Result<Self> {
        let magic = input.array::<8>()?;
        if &magic != SINGLE_MAGIC && &magic != MULTIPLE_MAGIC {
            return Err(invalid("unsupported thin reference event format"));
        }
        let project = ProjectId::from_bytes(input.array()?);
        let bases = if &magic == SINGLE_MAGIC {
            vec![ContentId::from_bytes(input.array()?)]
        } else {
            let count = usize::from(u16::from_be_bytes(input.array()?));
            if !(2..=MAX_DELTA_BASE_CANDIDATES).contains(&count) {
                return Err(Error::Limit("thin reference event bases"));
            }
            let mut bases = Vec::new();
            bases
                .try_reserve_exact(count)
                .map_err(|_| Error::Limit("thin reference event base allocation"))?;
            for _ in 0..count {
                let next = ContentId::from_bytes(input.array()?);
                if bases.last().is_some_and(|previous| *previous >= next) {
                    return Err(invalid("thin event bases are not strictly ordered"));
                }
                bases.push(next);
            }
            bases
        };
        Ok(Self {
            project,
            bases,
            complete_snapshot: ContentId::from_bytes(input.array()?),
            event: ContentId::from_bytes(input.array()?),
            objects: input.integer()?,
            receipts: input.integer()?,
        })
    }

    fn write(&self, output: &mut Encoder<'_, impl Write>) -> Result<()> {
        let multiple = self.bases.len() > 1;
        output.write(if multiple {
            MULTIPLE_MAGIC
        } else {
            SINGLE_MAGIC
        })?;
        output.write(self.project.as_bytes())?;
        if multiple {
            let count = u16::try_from(self.bases.len())
                .map_err(|_| Error::Limit("thin reference event bases"))?;
            output.write(&count.to_be_bytes())?;
        }
        for base in &self.bases {
            output.write(base.as_bytes())?;
        }
        output.write(self.complete_snapshot.as_bytes())?;
        output.write(self.event.as_bytes())?;
        output.write(&self.objects.to_be_bytes())?;
        output.write(&self.receipts.to_be_bytes())
    }

    fn report(&self, snapshot: ContentId, bytes: u64) -> RefEventDeltaReport {
        RefEventDeltaReport {
            project: self.project,
            snapshot,
            complete_snapshot: self.complete_snapshot,
            event: self.event,
            base: self.bases[0],
            bases: if self.bases.len() > 1 {
                self.bases.clone()
            } else {
                Vec::new()
            },
            bytes,
            objects: self.objects,
            receipts: self.receipts,
        }
    }
}

fn with_bases<T>(
    tx: &ReadTransaction,
    project: ProjectId,
    bases: &[ContentId],
    limits: MaintenanceLimits,
    start: Instant,
    done: impl FnOnce(&Index<'_>, &Index<'_>, VerificationReport) -> Result<T>,
) -> Result<T> {
    let profile = schema::read_profile(tx)?;
    require_scope(profile)?;
    if tx
        .open_table(META)?
        .get("project")?
        .is_none_or(|row| row.value() != project.as_bytes())
    {
        return Err(invalid("thin reference event base project changed"));
    }
    let objects = tx.open_table(OBJECTS)?;
    verify_selected_tables_then(
        IntegrityTables {
            source_ref_events: None,
            objects: tx.open_table(OBJECTS)?,
            transactions: tx.open_table(TRANSACTIONS)?,
            ref_events: Some(tx.open_table(REF_EVENTS)?),
        },
        project,
        true,
        bases,
        limits,
        start,
        |selected, report| {
            let scratch = redb::Database::builder()
                .set_cache_size(16 << 20)
                .create_file(tempfile::tempfile()?)?;
            let mut write = scratch.begin_write()?;
            write.set_durability(Durability::None)?;
            let mut receipts = write.open_table(RECEIPTS)?;
            for row in selected.iter()? {
                limits.deadline(start)?;
                let (key, _) = row?;
                let row = objects
                    .get(key.value())?
                    .ok_or_else(|| invalid("thin event base object disappeared"))?;
                let bytes = row.value();
                if matches!(
                    bytes.get(3).copied(),
                    Some(codec::REVISION | codec::MERGE_REVISION)
                ) {
                    let revision = crate::RevisionEnvelope::decode(bytes)?;
                    let key = revision.transaction();
                    if receipts
                        .insert(key.as_bytes().as_slice(), &[][..])?
                        .is_some()
                    {
                        return Err(invalid("thin event base repeats a transaction"));
                    }
                }
            }
            if receipts.len()? != report.transactions {
                return Err(invalid("thin event base receipt count changed"));
            }
            done(selected, &receipts, report)
        },
    )
}

fn write_row<const N: usize>(
    output: &mut Encoder<'_, impl Write>,
    key: &[u8],
    value: &[u8],
) -> Result<()> {
    if key.len() != N || (N == 16 && value.len() != 64) {
        return Err(invalid("invalid thin event row width"));
    }
    output.write(key)?;
    if N == 32 {
        output.write(&(value.len() as u64).to_be_bytes())?;
    }
    output.write(value)
}

fn write_difference<const N: usize>(
    output: &mut Encoder<'_, impl Write>,
    source: &impl ReadableTable<&'static [u8], &'static [u8]>,
    base: &Index<'_>,
    count: u64,
) -> Result<()> {
    let mut written = 0;
    for row in source.iter()? {
        output.limits.deadline(output.start)?;
        let (key, value) = row?;
        if base.get(key.value())?.is_none() {
            write_row::<N>(output, key.value(), value.value())?;
            written += 1;
        }
    }
    if written != count {
        return Err(invalid("thin event difference count changed"));
    }
    Ok(())
}

struct Row<const N: usize> {
    key: [u8; N],
    value: Vec<u8>,
}

fn read_row<const N: usize>(
    input: &mut Decoder<impl Read>,
    remaining: &mut u64,
    previous: &mut Option<[u8; N]>,
) -> Result<Option<Row<N>>> {
    if *remaining == 0 {
        return Ok(None);
    }
    let key = input.array::<N>()?;
    if previous.is_some_and(|old| old >= key) {
        return Err(invalid("thin event rows are not strictly ordered"));
    }
    let value = if N == 32 {
        input.field(input.limits.max_object_bytes)?
    } else {
        input.array::<64>()?.to_vec()
    };
    *remaining -= 1;
    *previous = Some(key);
    Ok(Some(Row { key, value }))
}

fn merge_rows<const N: usize>(
    base: &Index<'_>,
    source: &impl ReadableTable<&'static [u8], &'static [u8]>,
    input: &mut Decoder<impl Read>,
    mut remaining: u64,
    output: &mut Encoder<'_, impl Write>,
) -> Result<()> {
    let mut previous = None;
    let mut next = read_row::<N>(input, &mut remaining, &mut previous)?;
    for row in base.iter()? {
        let (key, _) = row?;
        let key = key.value();
        while next.as_ref().is_some_and(|row| row.key.as_slice() < key) {
            let row = next.take().expect("pending ordered row");
            write_row::<N>(output, &row.key, &row.value)?;
            next = read_row::<N>(input, &mut remaining, &mut previous)?;
        }
        if next.as_ref().is_some_and(|row| row.key.as_slice() == key) {
            return Err(invalid("thin event retransmits a base row"));
        }
        let value = source
            .get(key)?
            .ok_or_else(|| invalid("thin event base row disappeared"))?;
        write_row::<N>(output, key, value.value())?;
    }
    while let Some(row) = next {
        write_row::<N>(output, &row.key, &row.value)?;
        next = read_row::<N>(input, &mut remaining, &mut previous)?;
    }
    Ok(())
}

fn checked_total(base: u64, missing: u64) -> Result<u64> {
    base.checked_add(missing)
        .ok_or(Error::Limit("thin reference event rows"))
}

fn open_verified(
    path: &Path,
    expected: ContentId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<BufReader<File>> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() {
        return Err(Error::Invalid(
            "thin event requires a regular non-symlink file".into(),
        ));
    }
    if before.len() > limits.max_bytes {
        return Err(Error::Limit("thin reference event bytes"));
    }
    let file = File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() != before.len() {
        return Err(invalid("thin event input changed while opening"));
    }
    let mut reader = BufReader::new(file);
    let mut left = opened
        .len()
        .checked_sub(32)
        .ok_or_else(|| invalid("truncated thin event"))?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    while left != 0 {
        limits.deadline(start)?;
        let count = left.min(buffer.len() as u64) as usize;
        reader.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        left -= count as u64;
    }
    let mut trailer = [0; 32];
    reader.read_exact(&mut trailer)?;
    if ContentId::from_bytes(hash.finalize().into()) != expected
        || &trailer != expected.as_bytes()
        || reader.read(&mut [0])? != 0
    {
        return Err(invalid("thin reference event checksum mismatch"));
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(reader)
}

enum BaseSelection<'a> {
    Explicit(&'a [ContentId]),
    Offered {
        offer: &'a DeltaBaseOffer,
        all: bool,
    },
}

fn is_selected_revision(
    objects: &impl ReadableTable<&'static [u8], &'static [u8]>,
    selected: &Index<'_>,
    id: ContentId,
) -> Result<bool> {
    let key = id.as_bytes().as_slice();
    if selected.get(key)?.is_none() {
        return Ok(false);
    }
    let row = objects
        .get(key)?
        .ok_or_else(|| invalid("selected event base object is missing"))?;
    Ok(matches!(
        row.value().get(3).copied(),
        Some(codec::REVISION | codec::MERGE_REVISION)
    ))
}

fn choose_bases(
    tx: &ReadTransaction,
    selected: &Index<'_>,
    requested: BaseSelection<'_>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<Vec<ContentId>> {
    let objects = tx.open_table(OBJECTS)?;
    match requested {
        BaseSelection::Explicit(bases) => {
            for &base in bases {
                limits.deadline(start)?;
                if !is_selected_revision(&objects, selected, base)? {
                    return Err(Error::Invalid(
                        "thin event base is outside the selected revision closure".into(),
                    ));
                }
            }
            Ok(bases.to_vec())
        }
        BaseSelection::Offered { offer, all } => {
            let mut matching = Vec::new();
            for &id in &offer.candidates {
                limits.deadline(start)?;
                if is_selected_revision(&objects, selected, id)? {
                    if !all {
                        return Ok(vec![id]);
                    }
                    matching.push(id);
                }
            }
            if matching.is_empty() {
                return Err(Error::Invalid(
                    "no offered delta base is in the selected reference event closure".into(),
                ));
            }
            if matching.len() == 1 {
                return Ok(matching);
            }
            let mut graph = NativeGraph {
                table: objects,
                dag: true,
                started: start,
            };
            maximal_roots(&mut graph, offer.project, &matching, search_limits(limits))
        }
    }
}

impl Repository {
    /// Export an event while omitting one revision closure already present
    /// at the recipient. The base must be contained in the event capsule.
    pub fn export_ref_event_delta(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        base: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<RefEventDeltaReport> {
        self.export_ref_event_delta_for_bases(
            destination,
            staging,
            transaction,
            std::slice::from_ref(&base),
            limits,
        )
    }

    /// Omit the union of explicitly selected revision closures. Each revision
    /// must belong to the event capsule and be available at the recipient.
    pub fn export_ref_event_delta_for_bases(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        bases: &[ContentId],
        limits: MaintenanceLimits,
    ) -> Result<RefEventDeltaReport> {
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&bases.len()) {
            return Err(Error::Limit("thin reference event bases"));
        }
        let mut ordered = bases.to_vec();
        ordered.sort_unstable();
        if ordered.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::Invalid("duplicate thin reference event base".into()));
        }
        self.export_ref_event_delta_selected(
            destination,
            staging,
            transaction,
            BaseSelection::Explicit(&ordered),
            limits,
        )
    }

    /// Omit the first offered revision that belongs to the event's verified
    /// dependency closure. Candidate order is the recipient's preference.
    pub fn export_ref_event_delta_for_offer(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        offer: &DeltaBaseOffer,
        limits: MaintenanceLimits,
    ) -> Result<RefEventDeltaReport> {
        self.export_ref_event_delta_selected(
            destination,
            staging,
            transaction,
            BaseSelection::Offered { offer, all: false },
            limits,
        )
    }

    /// Omit the union of eligible offered revisions, removing any candidate
    /// already covered by a newer eligible revision.
    pub fn export_ref_event_delta_for_all_offered_bases(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        offer: &DeltaBaseOffer,
        limits: MaintenanceLimits,
    ) -> Result<RefEventDeltaReport> {
        self.export_ref_event_delta_selected(
            destination,
            staging,
            transaction,
            BaseSelection::Offered { offer, all: true },
            limits,
        )
    }

    fn export_ref_event_delta_selected(
        &self,
        destination: &Path,
        staging: &Path,
        transaction: TransactionId,
        requested: BaseSelection<'_>,
        limits: MaintenanceLimits,
    ) -> Result<RefEventDeltaReport> {
        let start = Instant::now();
        let parent = parent_of(destination);
        if !fs::symlink_metadata(parent)?.is_dir() || !fs::symlink_metadata(staging)?.is_dir() {
            return Err(Error::Invalid(
                "thin event requires real output and staging directories".into(),
            ));
        }
        if let BaseSelection::Offered { offer, .. } = &requested {
            offer.candidate_set(self.project(), true)?;
        }
        let (full, capsule, bases) = prepare_capsule(
            self,
            staging,
            staging,
            transaction,
            limits,
            start,
            |tx, selected| choose_bases(tx, selected, requested, limits, start),
        )?;
        drop(full);
        let mut temporary = NamedTempFile::new_in(parent)?;
        let report = {
            let tx = capsule.repo.db.begin_read()?;
            let mut writer = BufWriter::new(temporary.as_file_mut());
            let report = with_bases(
                &tx,
                self.project(),
                &bases,
                limits,
                start,
                |objects, receipts, base_report| {
                    let header = Header {
                        project: self.project(),
                        bases: bases.clone(),
                        complete_snapshot: capsule.report.snapshot,
                        event: capsule.report.event,
                        objects: capsule
                            .report
                            .objects
                            .checked_sub(base_report.objects)
                            .ok_or_else(|| {
                                invalid("thin event base is outside the selected closure")
                            })?,
                        receipts: capsule
                            .report
                            .receipts
                            .checked_sub(base_report.transactions)
                            .ok_or_else(|| {
                                invalid("thin event base receipts are outside the selected closure")
                            })?,
                    };
                    let mut output = Encoder {
                        inner: &mut writer,
                        hash: Sha256::new(),
                        bytes: 0,
                        limits,
                        start,
                    };
                    header.write(&mut output)?;
                    write_difference::<32>(
                        &mut output,
                        &tx.open_table(OBJECTS)?,
                        objects,
                        header.objects,
                    )?;
                    write_difference::<16>(
                        &mut output,
                        &tx.open_table(TRANSACTIONS)?,
                        receipts,
                        header.receipts,
                    )?;
                    output.write(transaction.as_bytes())?;
                    output.write(&(capsule.canonical.len() as u64).to_be_bytes())?;
                    output.write(&capsule.canonical)?;
                    let (snapshot, bytes) = output.finish()?;
                    Ok(header.report(snapshot, bytes))
                },
            )?;
            writer.flush()?;
            report
        };
        temporary.as_file().sync_all()?;
        limits.deadline(start)?;
        temporary
            .persist_noclobber(destination)
            .map_err(|error| error.error)?;
        sync_directory(parent)?;
        Ok(report)
    }

    /// Reconstruct the complete canonical capsule from verified local bases
    /// before using the ordinary typed staging and atomic event writer.
    pub fn import_ref_event_delta(
        &self,
        input: &Path,
        staging: &Path,
        snapshot: ContentId,
        event: ContentId,
        limits: MaintenanceLimits,
    ) -> Result<(RefEventDeltaReport, RefEventImportReport)> {
        let start = Instant::now();
        if !fs::symlink_metadata(staging)?.is_dir() {
            return Err(Error::Invalid(
                "thin event requires a real staging directory".into(),
            ));
        }
        let mut input = Decoder {
            inner: open_verified(input, snapshot, limits, start)?,
            hash: Sha256::new(),
            bytes: 0,
            limits,
            start,
        };
        let header = Header::read(&mut input)?;
        if header.project != self.project() || header.event != event {
            return Err(invalid("thin reference event project or identity mismatch"));
        }
        limits.counts(header.objects, 0, checked_total(header.receipts, 1)?)?;
        let mut temporary = NamedTempFile::new_in(staging)?;
        {
            let tx = self.db.begin_read()?;
            let profile = schema::read_profile(&tx)?;
            let mut writer = BufWriter::new(temporary.as_file_mut());
            with_bases(
                &tx,
                self.project(),
                &header.bases,
                limits,
                start,
                |objects, receipts, base_report| {
                    let objects_total = checked_total(base_report.objects, header.objects)?;
                    let receipts_total = checked_total(base_report.transactions, header.receipts)?;
                    limits.counts(objects_total, 0, checked_total(receipts_total, 1)?)?;
                    let mut output = Encoder {
                        inner: &mut writer,
                        hash: Sha256::new(),
                        bytes: 0,
                        limits,
                        start,
                    };
                    write_header(
                        &mut output,
                        profile,
                        self.project(),
                        ArchiveCounts {
                            base: [objects_total, 0, receipts_total],
                            ref_events: 1,
                            ..Default::default()
                        },
                    )?;
                    merge_rows::<32>(
                        objects,
                        &tx.open_table(OBJECTS)?,
                        &mut input,
                        header.objects,
                        &mut output,
                    )?;
                    merge_rows::<16>(
                        receipts,
                        &tx.open_table(TRANSACTIONS)?,
                        &mut input,
                        header.receipts,
                        &mut output,
                    )?;
                    let key = input.array::<16>()?;
                    let event = input.field(
                        limits
                            .max_object_bytes
                            .min(MAX_REF_UPDATE_EVENT_BYTES as u64),
                    )?;
                    output.write(&key)?;
                    output.write(&(event.len() as u64).to_be_bytes())?;
                    output.write(&event)?;
                    let (complete_snapshot, _) = output.finish()?;
                    if complete_snapshot != header.complete_snapshot {
                        return Err(invalid(
                            "thin event reconstructed capsule checksum mismatch",
                        ));
                    }
                    Ok(())
                },
            )?;
            writer.flush()?;
        }
        let (actual, bytes) = input.finish()?;
        if actual != snapshot {
            return Err(invalid("thin reference event checksum mismatch"));
        }
        let capsule = stage(
            temporary.path(),
            staging,
            self.project(),
            header.complete_snapshot,
            event,
            limits,
            start,
        )?;
        let report = header.report(actual, bytes);
        let imported = self.apply_ref_event_capsule(capsule, limits, start)?;
        Ok((report, imported))
    }
}
