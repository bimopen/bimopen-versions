// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Verified binary differences for opaque files, independent of stored chunking.
//!
//! Both complete artifacts are reconstructed and verified before differences
//! are emitted. Only fixed-block fingerprints are retained, not file copies.
//! Cost is linear in both file sizes and staging is linear in block count.
//! Results are provisional until this operation succeeds; they are diagnostics,
//! never semantic merge proposals or publication authority.
use super::{
    ByteSink, FileAdapter, OperationContext, OperationScope, RecordSource, opaque::OpaqueAdapter,
};
use crate::{ContentId, Error, Result};
use sha2::{Digest, Sha256};
use std::mem::size_of;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryBlock {
    pub length: usize,
    pub digest: ContentId,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    pub length: u64,
    pub digest: ContentId,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryChunkChange {
    pub ordinal: u64,
    pub offset: u64,
    pub before: Option<BinaryBlock>,
    pub after: Option<BinaryBlock>,
}
pub trait BinaryDiffSink {
    fn changed(&mut self, change: BinaryChunkChange, cx: &mut OperationContext<'_>) -> Result<()>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BinaryDiffReport {
    pub before: FileFingerprint,
    pub after: FileFingerprint,
    pub block_bytes: u32,
    pub changed_blocks: usize,
}

fn invalid(message: &'static str) -> Error {
    Error::Invalid(message.into())
}
fn check_scope(cx: &OperationContext<'_>, expected: &OperationScope) -> Result<()> {
    if !cx.same_scope(expected) {
        return Err(invalid("opaque diff callback replaced its context"));
    }
    cx.check()
}
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or(Error::Limit("opaque diff staging bytes"))
}
const FIXED_STAGING: usize = 1024;

struct Fingerprints {
    scope: OperationScope,
    block_bytes: usize,
    blocks: Vec<BinaryBlock>,
    capacity: usize,
    held: usize,
    block_hash: Sha256,
    block_length: usize,
    file_hash: Sha256,
    file_length: u64,
    failed: bool,
}
impl Fingerprints {
    fn new(block_bytes: usize, cx: &OperationContext<'_>) -> Self {
        Self {
            scope: cx.scope(),
            block_bytes,
            blocks: Vec::new(),
            capacity: 0,
            held: 0,
            block_hash: Sha256::new(),
            block_length: 0,
            file_hash: Sha256::new(),
            file_length: 0,
            failed: false,
        }
    }
    fn push_block(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        cx.charge_work(1)?;
        if self.blocks.len() == self.capacity {
            let capacity = self
                .capacity
                .checked_mul(2)
                .map(|n| n.max(1))
                .ok_or(Error::Limit("opaque diff block capacity"))?;
            let held = capacity
                .checked_mul(size_of::<BinaryBlock>())
                .ok_or(Error::Limit("opaque diff block capacity"))?;
            // Reserve the complete replacement while the previous allocation
            // is still live. Accounting concerns requested logical storage,
            // not allocator bookkeeping or a process-wide RSS guarantee.
            cx.reserve_staging(held)?;
            if self
                .blocks
                .try_reserve_exact(capacity - self.blocks.len())
                .is_err()
            {
                cx.release_staging(held)?;
                return Err(Error::Limit("opaque diff allocation"));
            }
            cx.release_staging(self.held)?;
            self.held = held;
            self.capacity = capacity;
        }
        self.blocks.push(BinaryBlock {
            length: self.block_length,
            digest: ContentId::from_bytes(self.block_hash.finalize_reset().into()),
        });
        self.block_length = 0;
        Ok(())
    }
    fn finish(&mut self, cx: &mut OperationContext<'_>) -> Result<FileFingerprint> {
        cx.check()?;
        if self.failed {
            return Err(invalid("opaque diff collector previously refused"));
        }
        if self.block_length != 0 {
            self.push_block(cx)?;
        }
        Ok(FileFingerprint {
            length: self.file_length,
            digest: ContentId::from_bytes(self.file_hash.clone().finalize().into()),
        })
    }
    fn release(&mut self, cx: &mut OperationContext<'_>) -> Result<()> {
        self.blocks = Vec::new();
        self.capacity = 0;
        let held = self.held;
        self.held = 0;
        cx.release_staging(held)
    }
}
impl ByteSink for Fingerprints {
    fn write(&mut self, bytes: &[u8], cx: &mut OperationContext<'_>) -> Result<()> {
        let result = (|| {
            if self.failed || !cx.same_scope(&self.scope) {
                return Err(invalid("opaque diff collector changed accounting scope"));
            }
            cx.charge_output(bytes.len())?;
            cx.charge_work(add(
                bytes
                    .len()
                    .checked_mul(2)
                    .ok_or(Error::Limit("opaque diff hash work"))?,
                1,
            )?)?;
            let length =
                u64::try_from(bytes.len()).map_err(|_| Error::Limit("opaque diff file length"))?;
            self.file_length = self
                .file_length
                .checked_add(length)
                .ok_or(Error::Limit("opaque diff file length"))?;
            self.file_hash.update(bytes);
            let mut remaining = bytes;
            while !remaining.is_empty() {
                cx.charge_work(1)?;
                let take = remaining.len().min(self.block_bytes - self.block_length);
                self.block_hash.update(&remaining[..take]);
                self.block_length += take;
                remaining = &remaining[take..];
                if self.block_length == self.block_bytes {
                    self.push_block(cx)?;
                }
            }
            cx.check()
        })();
        self.failed |= result.is_err();
        result
    }
}

/// Compares verified bytes using the adapter's preferred chunk size as the diff
/// block size. Each source may use any supported stored profile-1 chunk size.
/// The shared output budget includes both reconstructed byte streams even
/// though this diagnostic retains only hashes. Callback failure, cancellation
/// or a late deadline invalidates all emitted diagnostics from this call.
pub fn compare_files(
    adapter: &OpaqueAdapter,
    before: &dyn RecordSource,
    after: &dyn RecordSource,
    out: &mut dyn BinaryDiffSink,
    cx: &mut OperationContext<'_>,
) -> Result<BinaryDiffReport> {
    cx.check()?;
    let scope = cx.scope();
    let block_bytes = adapter.chunk_size() as usize;
    cx.reserve_staging(FIXED_STAGING)?;
    let mut left = Fingerprints::new(block_bytes, cx);
    let mut right = Fingerprints::new(block_bytes, cx);
    let result: Result<BinaryDiffReport> = (|| {
        adapter.recompose(before, &mut left, cx)?;
        check_scope(cx, &scope)?;
        let before = left.finish(cx)?;
        adapter.recompose(after, &mut right, cx)?;
        check_scope(cx, &scope)?;
        let after = right.finish(cx)?;
        let mut changed_blocks = 0usize;
        for ordinal in 0..left.blocks.len().max(right.blocks.len()) {
            cx.charge_work(1)?;
            let before = left.blocks.get(ordinal).copied();
            let after = right.blocks.get(ordinal).copied();
            if before != after {
                let ordinal = u64::try_from(ordinal)
                    .map_err(|_| Error::Limit("opaque diff block ordinal"))?;
                let offset = ordinal
                    .checked_mul(u64::from(adapter.chunk_size()))
                    .ok_or(Error::Limit("opaque diff byte offset"))?;
                changed_blocks = add(changed_blocks, 1)?;
                out.changed(
                    BinaryChunkChange {
                        ordinal,
                        offset,
                        before,
                        after,
                    },
                    cx,
                )?;
                check_scope(cx, &scope)?;
            }
        }
        cx.check()?;
        Ok(BinaryDiffReport {
            before,
            after,
            block_bytes: adapter.chunk_size(),
            changed_blocks,
        })
    })();
    // A substituted context owns different reservations. Drop our buffers but
    // never subtract them from that unrelated accounting scope.
    if !cx.same_scope(&scope) {
        return Err(invalid("opaque diff callback replaced its context"));
    }
    let left_release = left.release(cx);
    let right_release = right.release(cx);
    let fixed_release = cx.release_staging(FIXED_STAGING);
    let report = result?;
    left_release?;
    right_release?;
    fixed_release?;
    Ok(report)
}
