// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical native-save journal profile 1. Decoding yields data, never evidence.
use super::{DecodedJournal, JournalLimits, JournalPlan};
use crate::{
    Error, RecordKey, Result,
    repository::session::{NATIVE_VERSION, NativeBatch, NativeRecordChange, PROJECTION},
};
use gitb_core::{ContentId, ProjectId, TransactionId};
use std::mem::size_of;

const MAGIC: &[u8; 8] = b"GBNJS001";
const FIXED: usize = 201;
const PHASE_OFFSET: usize = 8;

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("native journal envelope bytes"))
}
fn cap(n: usize, max: usize) -> Result<()> {
    if n > max {
        Err(Error::Limit("native journal envelope bytes"))
    } else {
        Ok(())
    }
}
pub(super) fn branch(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-/.".contains(&b))
        || value
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(Error::Invalid("native journal portable branch"));
    }
    Ok(())
}
fn profile(batch: &NativeBatch) -> Result<()> {
    if batch.projection != PROJECTION || batch.native_version != NATIVE_VERSION {
        return Err(Error::Invalid(
            "unsupported native journal codec/projection",
        ));
    }
    Ok(())
}
/// Complete cheap length pass, before sorting, encoding or allocation.
pub(super) fn encoded_len(
    batch: &NativeBatch,
    plan: &JournalPlan,
    limits: JournalLimits,
) -> Result<usize> {
    profile(batch)?;
    branch(&batch.branch)?;
    branch(&plan.branch)?;
    if batch.message.len() > 4096 || batch.changes.is_empty() {
        return Err(Error::Invalid("native journal message or empty batch"));
    }
    let mut n = add(
        FIXED,
        add(
            add(plan.branch.len(), batch.branch.len())?,
            batch.message.len(),
        )?,
    )?;
    for change in &batch.changes {
        n = add(n, add(11, change.key.key_len())?)?;
        if change.expected_record.is_some() {
            n = add(n, 32)?;
        }
        if let Some(raw) = &change.replacement {
            n = add(n, add(8, raw.len())?)?;
        }
    }
    cap(add(n, 32)?, limits.max_envelope_bytes)?;
    Ok(n)
}
fn field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    out.extend_from_slice(
        &u64::try_from(bytes.len())
            .map_err(|_| Error::Limit("native journal length"))?
            .to_be_bytes(),
    );
    out.extend_from_slice(bytes);
    Ok(())
}
fn key(out: &mut Vec<u8>, key: &RecordKey) -> Result<()> {
    let len = add(1, key.key_len())?;
    out.extend_from_slice(
        &u64::try_from(len)
            .map_err(|_| Error::Limit("native journal key"))?
            .to_be_bytes(),
    );
    match key {
        RecordKey::Meta(v) => {
            out.push(0);
            out.extend_from_slice(v.as_bytes());
        }
        RecordKey::Blob(v) => {
            out.push(4);
            out.extend_from_slice(v);
        }
        RecordKey::Element(v)
        | RecordKey::Type(v)
        | RecordKey::View(v)
        | RecordKey::Family(v)
        | RecordKey::Journal(v) => {
            out.push(match key {
                RecordKey::Element(_) => 1,
                RecordKey::Type(_) => 2,
                RecordKey::View(_) => 3,
                RecordKey::Family(_) => 5,
                _ => 6,
            });
            out.extend_from_slice(&v.to_be_bytes());
        }
    }
    Ok(())
}
pub(super) fn encode(
    batch: &NativeBatch,
    plan: &JournalPlan,
    model: ContentId,
    limits: JournalLimits,
) -> Result<Vec<u8>> {
    let size = encoded_len(batch, plan, limits)?;
    let mut ordered = Vec::new();
    ordered
        .try_reserve_exact(batch.changes.len())
        .map_err(|_| Error::Limit("native journal ordering"))?;
    ordered.extend(batch.changes.iter());
    ordered.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    if ordered.windows(2).any(|p| p[0].key == p[1].key) {
        return Err(Error::Invalid("duplicate native journal key"));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(size)
        .map_err(|_| Error::Limit("native journal envelope allocation"))?;
    out.extend_from_slice(MAGIC);
    out.push(0);
    out.extend_from_slice(&batch.projection.to_be_bytes());
    out.extend_from_slice(&batch.native_version.to_be_bytes());
    out.extend_from_slice(batch.project.as_bytes());
    out.extend_from_slice(batch.expected_head.as_bytes());
    out.extend_from_slice(batch.transaction.as_bytes());
    out.extend_from_slice(model.as_bytes());
    out.extend_from_slice(&plan.consumer);
    out.extend_from_slice(&plan.generation.to_be_bytes());
    out.extend_from_slice(plan.intent_transaction.as_bytes());
    out.extend_from_slice(plan.completion_transaction.as_bytes());
    field(&mut out, plan.branch.as_bytes())?;
    field(&mut out, batch.branch.as_bytes())?;
    field(&mut out, batch.message.as_bytes())?;
    out.extend_from_slice(
        &u64::try_from(ordered.len())
            .map_err(|_| Error::Limit("native journal changes"))?
            .to_be_bytes(),
    );
    for change in ordered {
        key(&mut out, &change.key)?;
        match change.expected_record {
            None => out.push(0),
            Some(id) => {
                out.push(1);
                out.extend_from_slice(id.as_bytes());
            }
        }
        match &change.replacement {
            None => out.push(0),
            Some(raw) => {
                out.push(1);
                field(&mut out, raw)?;
            }
        }
    }
    if out.len() != size {
        return Err(Error::Invalid("native journal frame size"));
    }
    Ok(out)
}
pub(super) fn completion(pending: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(add(pending.len(), 32)?)
        .map_err(|_| Error::Limit("native journal completion allocation"))?;
    bytes.extend_from_slice(pending);
    bytes[PHASE_OFFSET] = 1;
    bytes.extend_from_slice(&[0; 32]);
    Ok(bytes)
}
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = add(self.at, n)?;
        let value = self
            .bytes
            .get(self.at..end)
            .ok_or(Error::Invalid("truncated native journal"))?;
        self.at = end;
        Ok(value)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| Error::Invalid("native journal field"))
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn field(&mut self, max: usize) -> Result<&'a [u8]> {
        let n = usize::try_from(self.u64()?).map_err(|_| Error::Limit("native journal length"))?;
        cap(n, max)?;
        self.take(n)
    }
    fn flag(&mut self) -> Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Invalid("native journal option flag")),
        }
    }
}
fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| Error::Invalid("native journal UTF-8"))
}
struct Entry<'a> {
    key: &'a [u8],
    expected: Option<ContentId>,
    replacement: Option<&'a [u8]>,
}
fn entry<'a>(r: &mut Reader<'a>, max: usize) -> Result<Entry<'a>> {
    let key = r.field(max)?;
    let (&tag, payload) = key
        .split_first()
        .ok_or(Error::Invalid("native journal empty key"))?;
    match tag {
        0 => {
            text(payload)?;
        }
        4 => {}
        1..=3 | 5..=6 if payload.len() == 8 => {}
        _ => return Err(Error::Invalid("native journal key namespace/width")),
    }
    let expected = if r.flag()? {
        Some(ContentId::from_bytes(r.array()?))
    } else {
        None
    };
    let replacement = if r.flag()? { Some(r.field(max)?) } else { None };
    Ok(Entry {
        key,
        expected,
        replacement,
    })
}
struct Layout<'a> {
    consumer: [u8; 16],
    generation: u64,
    intent: TransactionId,
    completion: TransactionId,
    journal_branch: &'a str,
    branch: &'a str,
    message: &'a str,
    project: ProjectId,
    base: ContentId,
    transaction: TransactionId,
    model_request: ContentId,
    model_revision: Option<ContentId>,
    count: usize,
    rows_at: usize,
}
/// Validate the entire borrowed frame and staging bound before any owned copy.
fn inspect(bytes: &[u8], limits: JournalLimits) -> Result<Layout<'_>> {
    cap(bytes.len(), limits.max_envelope_bytes)?;
    let mut r = Reader { bytes, at: 0 };
    if r.take(8)? != MAGIC {
        return Err(Error::Invalid("unsupported native journal profile"));
    }
    let phase = r.byte()?;
    if phase > 1 {
        return Err(Error::Invalid("unsupported native journal phase"));
    }
    if u32::from_be_bytes(r.array()?) != PROJECTION
        || u32::from_be_bytes(r.array()?) != NATIVE_VERSION
    {
        return Err(Error::Invalid(
            "unsupported native journal codec/projection",
        ));
    }
    let project = ProjectId::from_bytes(r.array()?);
    let base = ContentId::from_bytes(r.array()?);
    let transaction = TransactionId::from_bytes(r.array()?);
    let model_request = ContentId::from_bytes(r.array()?);
    let consumer = r.array()?;
    let generation = r.u64()?;
    let intent = TransactionId::from_bytes(r.array()?);
    let completion = TransactionId::from_bytes(r.array()?);
    let journal_branch = text(r.field(128)?)?;
    let model_branch = text(r.field(128)?)?;
    let message = text(r.field(4096)?)?;
    branch(journal_branch)?;
    branch(model_branch)?;
    if journal_branch == model_branch
        || transaction == intent
        || transaction == completion
        || intent == completion
    {
        return Err(Error::Invalid("native journal distinct context"));
    }
    let count = usize::try_from(r.u64()?).map_err(|_| Error::Limit("native journal changes"))?;
    if count == 0 || count > (bytes.len() - r.at) / 11 {
        return Err(Error::Invalid("native journal change count"));
    }
    let staging = bytes
        .len()
        .checked_mul(2)
        .and_then(|n| {
            count
                .checked_mul(size_of::<NativeRecordChange>() + 32)
                .and_then(|m| n.checked_add(m))
        })
        .and_then(|n| n.checked_add(4096))
        .ok_or(Error::Limit("native journal decode staging"))?;
    cap(staging, limits.max_staging_bytes)?;
    let rows_at = r.at;
    let mut previous: Option<&[u8]> = None;
    for _ in 0..count {
        let row = entry(&mut r, limits.max_envelope_bytes)?;
        if previous.is_some_and(|key| key >= row.key) {
            return Err(Error::Invalid("noncanonical native journal keys"));
        }
        previous = Some(row.key);
    }
    let model_revision = if phase == 1 {
        Some(ContentId::from_bytes(r.array()?))
    } else {
        None
    };
    if r.at != bytes.len() {
        return Err(Error::Invalid("trailing native journal bytes"));
    }
    Ok(Layout {
        consumer,
        generation,
        intent,
        completion,
        journal_branch,
        branch: model_branch,
        message,
        project,
        base,
        transaction,
        model_request,
        model_revision,
        count,
        rows_at,
    })
}
fn copy(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut value = Vec::new();
    value
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Limit("native journal decode allocation"))?;
    value.extend_from_slice(bytes);
    Ok(value)
}
fn string(value: &str) -> Result<String> {
    String::from_utf8(copy(value.as_bytes())?).map_err(|_| Error::Invalid("native journal UTF-8"))
}
pub(super) fn decode(bytes: &[u8], limits: JournalLimits) -> Result<DecodedJournal> {
    let view = inspect(bytes, limits)?;
    let mut changes = Vec::new();
    changes
        .try_reserve_exact(view.count)
        .map_err(|_| Error::Limit("native journal decode changes"))?;
    let mut r = Reader {
        bytes,
        at: view.rows_at,
    };
    for _ in 0..view.count {
        let row = entry(&mut r, limits.max_envelope_bytes)?;
        changes.push(NativeRecordChange {
            key: RecordKey::decode(row.key)?,
            expected_record: row.expected,
            replacement: row.replacement.map(copy).transpose()?,
        });
    }
    Ok(DecodedJournal {
        plan: JournalPlan {
            branch: string(view.journal_branch)?,
            intent_transaction: view.intent,
            completion_transaction: view.completion,
            consumer: view.consumer,
            generation: view.generation,
        },
        batch: NativeBatch {
            projection: PROJECTION,
            native_version: NATIVE_VERSION,
            project: view.project,
            branch: string(view.branch)?,
            expected_head: view.base,
            transaction: view.transaction,
            message: string(view.message)?,
            changes,
        },
        model_request: view.model_request,
        model_revision: view.model_revision,
    })
}

#[cfg(test)]
#[path = "journal_codec_tests.rs"]
mod tests;
