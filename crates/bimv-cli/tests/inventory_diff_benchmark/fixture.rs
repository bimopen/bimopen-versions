// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, InventorySnapshot, MaintenanceLimits, ProjectId, Repository, Result, TransactionId,
    adapter::{ByteSource, Clock, NeverCancelled, OperationContext, OperationLimits},
    project_directory::{
        DirectoryEncodingLimits, InventoryDirectoryInput, InventoryFileInput, InventoryFileRequest,
        InventoryPackLimits, InventoryPathLimits, InventoryRepository, StagedInventoryPack,
    },
};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    path::Path,
    time::{Duration, Instant},
};

const FILES_PER_DIRECTORY: usize = 1_000;
const PAYLOAD: &[u8] = b"small benchmark payload";
const PATH_LIMITS: InventoryPathLimits = InventoryPathLimits {
    max_path_segments: 2,
    directory: DirectoryEncodingLimits {
        max_entries: 2_000,
        max_name_bytes: 256 << 10,
        max_encoded_bytes: 512 << 10,
    },
};
const PACK_LIMITS: InventoryPackLimits = InventoryPackLimits {
    max_objects: 150_000,
    max_object_bytes: 512 << 10,
    max_total_bytes: 256 << 20,
};

pub fn build(repo: &Path, scratch: &Path) -> (ContentId, ContentId, ContentId) {
    let limits = MaintenanceLimits {
        max_objects: 250_000,
        max_pending_work: 150_000,
        max_bytes: 512 << 20,
        max_scratch_bytes: 256 << 20,
        max_duration: Duration::from_secs(900),
        ..MaintenanceLimits::default()
    };
    let initial = transition(repo, scratch);
    let base = append(repo, &scratch.join("base.pack"), initial, 0..99, 3, limits);
    let head = append(repo, &scratch.join("head.pack"), base, 99..100, 4, limits);
    (initial, base, head)
}

fn transition(repo: &Path, scratch: &Path) -> ContentId {
    let project = ProjectId::from_bytes([61; 16]);
    drop(Repository::create(repo, project).unwrap());
    let original = scratch.join("original.bin");
    fs::write(&original, b"Benchmark model").unwrap();
    let saved = super::cli(&[
        "opaque",
        "save",
        path(repo),
        path(&original),
        "--transaction",
        &TransactionId::from_bytes([1; 16]).to_string(),
    ]);
    let base = saved["receipt"]["revision"].as_str().unwrap();
    let handle = Repository::open(repo).unwrap();
    handle
        .upgrade_merge_dag(MaintenanceLimits::default())
        .unwrap();
    handle
        .upgrade_ref_events(MaintenanceLimits::default())
        .unwrap();
    drop(handle);
    let pack_path = scratch.join("transition.pack");
    let prepared = super::cli(&[
        "inventory-pack",
        "prepare",
        path(repo),
        path(&pack_path),
        "--base",
        base,
        "--identity",
        &ContentId::hash(b"benchmark model identity").to_string(),
        "--name",
        "Model",
        "--key",
        "model",
        "--transaction",
        &TransactionId::from_bytes([2; 16]).to_string(),
    ]);
    let head = prepared["head"].as_str().unwrap();
    super::cli(&[
        "inventory-pack",
        "transition",
        path(repo),
        path(&pack_path),
        "main",
        "--base",
        base,
        "--head",
        head,
        "--confirm-transition",
    ]);
    fs::remove_file(pack_path).unwrap();
    head.parse().unwrap()
}

fn append(
    repo: &Path,
    pack_path: &Path,
    base: ContentId,
    range: std::ops::Range<usize>,
    transaction: u8,
    limits: MaintenanceLimits,
) -> ContentId {
    let first_directory = range.start;
    let directory_names: Vec<_> = range.map(|index| format!("group-{index:03}")).collect();
    let directory_keys: Vec<_> = directory_names.iter().map(|name| [name.as_str()]).collect();
    let create: Vec<_> = directory_names
        .iter()
        .zip(&directory_keys)
        .map(|(name, keys)| InventoryDirectoryInput { keys, name })
        .collect();
    let names: Vec<_> = (0..FILES_PER_DIRECTORY)
        .map(|file| format!("file-{file:04}.bin"))
        .collect();
    let count = directory_keys
        .len()
        .checked_mul(FILES_PER_DIRECTORY)
        .unwrap();
    let mut sources = vec![TinySource(PAYLOAD); count];
    let mut files: Vec<_> = sources
        .iter_mut()
        .enumerate()
        .map(|(index, source)| {
            let directory = index / FILES_PER_DIRECTORY;
            let ordinal = index % FILES_PER_DIRECTORY;
            let name = &names[ordinal];
            let identity = ContentId::hash(
                format!(
                    "inventory-diff-benchmark/{}/{ordinal}",
                    first_directory + directory
                )
                .as_bytes(),
            );
            InventoryFileInput {
                request: InventoryFileRequest {
                    base,
                    directory_keys: &directory_keys[directory],
                    key: name,
                    name,
                    identity,
                    expected: None,
                    transaction: TransactionId::from_bytes([transaction; 16]),
                    message: "Add synthetic benchmark files",
                },
                input: source,
            }
        })
        .collect();
    let clock = FixtureClock(Instant::now());
    let mut context = OperationContext::new(
        OperationLimits {
            max_metadata_bytes: 512 << 20,
            max_record_bytes: 512 << 20,
            max_input_bytes: 512 << 20,
            max_output_bytes: 512 << 20,
            max_edges: 2_000_000,
            max_work: 2_000_000_000,
            max_staging_bytes: 512 << 20,
            max_duration: limits.max_duration,
            ..OperationLimits::default()
        },
        &clock,
        &NeverCancelled,
    )
    .unwrap();
    let snapshot = InventorySnapshot::open(repo).unwrap();
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(pack_path)
        .unwrap();
    let mut output = BufWriter::new(file);
    let endpoints = snapshot
        .write_inventory_batch_with_directories(
            &mut files,
            &create,
            PATH_LIMITS,
            PACK_LIMITS,
            &mut context,
            &mut output,
        )
        .unwrap();
    output.flush().unwrap();
    drop(output);
    drop(snapshot);
    drop(files);
    drop(sources);

    let input = BufReader::new(File::open(pack_path).unwrap());
    let staged = StagedInventoryPack::stage(input, endpoints, PACK_LIMITS).unwrap();
    let receiver = InventoryRepository::open(repo).unwrap();
    let receipt = receiver.apply_pack("main", &staged, limits).unwrap();
    assert_eq!(receipt.revision, endpoints.head);
    fs::remove_file(pack_path).unwrap();
    receipt.revision
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

struct FixtureClock(Instant);

impl Clock for FixtureClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

#[derive(Clone, Copy)]
struct TinySource(&'static [u8]);

impl ByteSource for TinySource {
    fn read(&mut self, buffer: &mut [u8], context: &mut OperationContext<'_>) -> Result<usize> {
        let count = buffer.len().min(self.0.len());
        context.charge_input(count)?;
        buffer[..count].copy_from_slice(&self.0[..count]);
        self.0 = &self.0[count..];
        Ok(count)
    }
}
