// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only native storage diagnostics. No repair or adoption is implicit.
use clap::{Args, Subcommand};
use gitb_core::Repository;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum StorageCommand {
    /// Inspect storage evidence without repairing or changing repository files.
    Status { path: PathBuf },
    /// Rebuild completed acknowledged history into a new physical replica.
    Recover {
        source: PathBuf,
        destination: PathBuf,
        #[command(flatten)]
        limits: RecoveryBudget,
    },
}

#[derive(Args)]
pub(crate) struct RecoveryBudget {
    #[arg(long, default_value_t = 10_000)]
    max_floors: usize,
    #[arg(long, default_value_t = 8_u64 << 30)]
    max_redo_bytes: u64,
    #[command(flatten)]
    maintenance: crate::MaintenanceArgs,
}
impl RecoveryBudget {
    fn limits(&self) -> gitb_core::RecoveryLimits {
        gitb_core::RecoveryLimits {
            max_floors: self.max_floors,
            max_redo_bytes: self.max_redo_bytes,
            maintenance: self.maintenance.limits(),
        }
    }
}

pub(crate) fn run(command: StorageCommand) -> Result<Value, Box<dyn std::error::Error>> {
    match command {
        StorageCommand::Status { path } => {
            let status = Repository::storage_status(path)?;
            Ok(json!({"storage":status,"read_only":true}))
        }
        StorageCommand::Recover {
            source,
            destination,
            limits,
        } => {
            let (_repository, report) =
                Repository::recover_completed_storage(source, destination, limits.limits())?;
            Ok(json!({"recovery":report,"original_unchanged":true}))
        }
    }
}

/// Preserve storage classifications through adapter errors without inferring
/// whether an uncertain operation was applied. Bound traversal defensively.
pub(crate) fn error_code(mut error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    for _ in 0..32 {
        // Transparent adapter wrappers delegate `source` to the inner error's
        // source, so explicitly retain the typed native leaf as well.
        let storage = error
            .downcast_ref::<gitb_core::Error>()
            .or_else(|| match error.downcast_ref::<gitb_bimopen::Error>() {
                Some(gitb_bimopen::Error::Core(storage)) => Some(storage),
                _ => None,
            });
        if let Some(storage) = storage {
            return match storage {
                gitb_core::Error::StorageQuarantined(_) => Some("storage_quarantined"),
                gitb_core::Error::StorageUncertain(_) => Some("storage_uncertain"),
                gitb_core::Error::LegacyStorageReadOnly => Some("legacy_storage_read_only"),
                _ => None,
            };
        }
        error = error.source()?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn storage_error_codes_survive_adapter_wrapping() {
        let error = gitb_bimopen::Error::Core(gitb_core::Error::StorageUncertain(
            "test commit outcome".into(),
        ));
        assert_eq!(error_code(&error), Some("storage_uncertain"));
        assert_eq!(
            error_code(&gitb_core::Error::StorageQuarantined("test".into())),
            Some("storage_quarantined")
        );
        assert_eq!(
            error_code(&gitb_core::Error::LegacyStorageReadOnly),
            Some("legacy_storage_read_only")
        );
        assert_eq!(error_code(&gitb_core::Error::HeadChanged), None);
    }

    #[test]
    fn storage_status_has_an_explicit_read_only_command() {
        let cli = crate::Cli::try_parse_from(["gitb", "storage", "status", "repository"]).unwrap();
        assert!(matches!(
            cli.command,
            crate::Command::Storage {
                command: StorageCommand::Status { .. }
            }
        ));
    }

    #[test]
    fn recovery_budgets_are_explicit_and_configurable() {
        let cli = crate::Cli::try_parse_from([
            "gitb",
            "storage",
            "recover",
            "source",
            "destination",
            "--max-floors",
            "123",
            "--max-redo-bytes",
            "16000000000",
            "--max-objects",
            "25000000",
            "--max-bytes",
            "16000000000",
            "--max-seconds",
            "3600",
        ])
        .unwrap();
        let crate::Command::Storage {
            command: StorageCommand::Recover { limits, .. },
        } = cli.command
        else {
            panic!("recovery command")
        };
        let limits = limits.limits();
        assert_eq!(limits.max_floors, 123);
        assert_eq!(limits.max_redo_bytes, 16_000_000_000);
        assert_eq!(limits.maintenance.max_objects, 25_000_000);
        assert_eq!(limits.maintenance.max_bytes, 16_000_000_000);
        assert_eq!(limits.maintenance.max_duration.as_secs(), 3600);
    }

    #[test]
    fn storage_status_preserves_every_repository_file() {
        fn files(path: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            let mut result = std::collections::BTreeMap::new();
            for entry in std::fs::read_dir(path).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    result.extend(files(&entry.path()));
                } else {
                    result.insert(entry.path(), std::fs::read(entry.path()).unwrap());
                }
            }
            result
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("repository");
        let repository =
            Repository::create(&path, gitb_core::ProjectId::from_bytes([91; 16])).unwrap();
        drop(repository);
        let before = files(&path);
        assert!(!before.is_empty());
        let output = run(StorageCommand::Status { path: path.clone() }).unwrap();
        assert_eq!(output["read_only"], true);
        assert_eq!(files(&path), before);
    }

    #[test]
    fn explicit_recovery_retains_latest_acknowledged_edit_without_changing_source() {
        use gitb_core::{Change, CommitRequest, ElementId, ProjectId, TransactionId};
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let destination = directory.path().join("recovered");
        drop(Repository::create(&source, ProjectId::from_bytes([92; 16])).unwrap());
        let previous = std::fs::read(source.join("repository.redb")).unwrap();
        let repository = Repository::open(&source).unwrap();
        let element = ElementId::from_bytes([93; 16]);
        let receipt = repository
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([94; 16]),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"acknowledged history".to_vec()),
                }],
                message: "A retained CLI recovery fixture".into(),
            })
            .unwrap();
        drop(repository);
        let witness = std::fs::read(source.join(".gitb-storage/witness.json")).unwrap();
        std::fs::write(source.join("repository.redb"), &previous).unwrap();
        assert_eq!(
            Repository::storage_status(&source).unwrap().state,
            "quarantined"
        );
        let cli = crate::Cli::try_parse_from([
            "gitb",
            "storage",
            "recover",
            source.to_str().unwrap(),
            destination.to_str().unwrap(),
        ])
        .unwrap();
        let crate::Command::Storage { command } = cli.command else {
            panic!("storage command")
        };
        let output = run(command).unwrap();
        assert_eq!(output["original_unchanged"], true);
        let recovered = Repository::open(&destination).unwrap();
        assert_eq!(recovered.head("main").unwrap(), Some(receipt.revision));
        assert_eq!(
            recovered.value(receipt.revision, element).unwrap(),
            Some(b"acknowledged history".to_vec())
        );
        assert_eq!(
            std::fs::read(source.join("repository.redb")).unwrap(),
            previous
        );
        assert_eq!(
            std::fs::read(source.join(".gitb-storage/witness.json")).unwrap(),
            witness
        );
    }

    #[test]
    fn storage_status_does_not_create_a_missing_directory() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing");
        let _ = run(StorageCommand::Status {
            path: missing.clone(),
        });
        assert!(!missing.exists());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }
}
