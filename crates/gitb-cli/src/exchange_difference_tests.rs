// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure CLI output and error boundaries; no substitute for native verification.
use super::*;
use gitb_core::TransactionId;
use serde_json::json;

fn source_row(key: ReplicaInventoryKey) -> ReplicaInventoryDifferenceRow {
    ReplicaInventoryDifferenceRow::SourceOnly(ReplicaInventoryRow {
        key,
        value_bytes: 17,
        value_commitment: ContentId::hash(b"opaque value commitment"),
    })
}
fn wire(value: Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&json!({"api_version":1,"ok":true,"result":value})).unwrap();
    bytes.push(b'\n');
    bytes
}
#[test]
fn redacted_key_identity_separates_project_and_native_key_domains() {
    let project = ProjectId::from_bytes([227; 16]);
    let transaction = TransactionId::from_bytes([8; 16]);
    let key = ReplicaInventoryKey::Transaction(transaction);
    let (kind, id) = key_identity(project, &key);
    assert_eq!(kind, "transaction");
    assert_eq!(key_identity(project, &key), (kind, id));
    assert_ne!(id, key_identity(ProjectId::from_bytes([228; 16]), &key).1);
    assert_ne!(
        id,
        key_identity(project, &ReplicaInventoryKey::RefEvent(transaction)).1
    );
    let name = "private/reference/location";
    let reference = key_identity(project, &ReplicaInventoryKey::Reference(name.into()));
    assert_eq!(reference.0, "reference");
    assert_ne!(reference.1, ContentId::hash(name.as_bytes()));
    assert_ne!(
        reference.1,
        key_identity(
            project,
            &ReplicaInventoryKey::Reference(format!("{name}/other"))
        )
        .1
    );
}
#[test]
fn row_serialization_exposes_only_declared_commitments_and_value_lengths() {
    let project = ProjectId::from_bytes([227; 16]);
    let secret = "private/reference/location";
    let row = source_row(ReplicaInventoryKey::Reference(secret.into()));
    let value = serde_json::to_value(redacted(project, &row)).unwrap();
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 4);
    assert_eq!(value["kind"], "source_only");
    assert_eq!(value["key_kind"], "reference");
    assert_eq!(value["source"]["value_bytes"], 17);
    assert_eq!(value["source"].as_object().unwrap().len(), 2);
    assert!(!value.to_string().contains(secret));
    assert!(object.get("target").is_none());
    assert!(object.get("key").is_none());
    assert!(object.get("payload").is_none());
    assert!(object.get("path").is_none());
    assert!(object.get("transaction").is_none());
}
#[test]
fn counted_success_bytes_match_actual_global_json_wrapper_and_newline_with_escaping() {
    let mut output = Output::new();
    output.profile = "unicode-λ\nquote-\"-slash-\\";
    output.rows.push(redacted(
        ProjectId::from_bytes([227; 16]),
        &source_row(ReplicaInventoryKey::Reference("private/name".into())),
    ));
    output.recount();
    output.pages = 10;
    output.work = Work {
        rows: 999,
        value_bytes: 10000,
    };
    let actual = wire(serde_json::to_value(&output).unwrap());
    assert_eq!(success_bytes(&output).unwrap(), actual.len());
    assert_eq!(*actual.last().unwrap(), b'\n');
    assert!(actual.starts_with(b"{\"api_version\":1,\"ok\":true,\"result\":"));
}
#[test]
fn exact_empty_envelope_cap_is_accepted_and_one_byte_less_is_refused() {
    let output = Output::new();
    let exact = success_bytes(&output).unwrap();
    let value = finish(output, exact).unwrap();
    assert_eq!(value["truncated"], true);
    assert_eq!(value["complete"], false);
    assert_eq!(wire(value).len(), exact);
    assert!(finish(Output::new(), exact - 1).is_err());
}
#[test]
fn byte_truncation_reports_counts_for_returned_prefix_without_durable_cursor() {
    let project = ProjectId::from_bytes([227; 16]);
    let mut output = Output::new();
    output.complete = true;
    output.stop_reason = "complete";
    output.pages = 2;
    output.work = Work {
        rows: 64,
        value_bytes: 4096,
    };
    for n in 0..3 {
        output.rows.push(redacted(
            project,
            &source_row(ReplicaInventoryKey::Transaction(TransactionId::from_bytes(
                [n; 16],
            ))),
        ));
    }
    output.recount();
    let original = serde_json::to_value(&output).unwrap()["rows"]
        .as_array()
        .unwrap()
        .clone();
    let mut reference = Output::new();
    reference.rows = output.rows[..1].to_vec();
    reference.stop_reason = "output_bytes";
    reference.pages = output.pages;
    reference.work = Work {
        rows: 64,
        value_bytes: 4096,
    };
    reference.recount();
    let cap = success_bytes(&reference).unwrap();
    let value = finish(output, cap).unwrap();
    assert_eq!(value["rows"].as_array().unwrap(), &original[..1]);
    assert_eq!(value["counts"]["source_only"], 1);
    assert_eq!(value["counts"]["target_only"], 0);
    assert_eq!(value["counts"]["different"], 0);
    assert_eq!(value["complete"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["stop_reason"], "output_bytes");
    assert_eq!(value["work"]["rows"], 64);
    assert_eq!(value["durable_resume"], false);
    assert!(value.get("next").is_none());
    assert!(wire(value).len() <= cap);
}
#[test]
fn static_stage_errors_hide_sensitive_causes_but_preserve_typed_storage_codes() {
    for (cause, code) in [
        (
            Error::StorageQuarantined("secret local path and record context".into()),
            "storage_quarantined",
        ),
        (
            Error::StorageUncertain("secret local path and record context".into()),
            "storage_uncertain",
        ),
        (Error::LegacyStorageReadOnly, "legacy_storage_read_only"),
    ] {
        let wrapped = protected(cause, "source inventory verification failed");
        assert_eq!(wrapped.to_string(), "source inventory verification failed");
        assert!(!wrapped.to_string().contains("secret"));
        assert_eq!(crate::storage::error_code(wrapped.as_ref()), Some(code));
    }
    let wrapped = protected(
        Error::Integrity("secret native corruption details".into()),
        "comparison verification failed",
    );
    assert_eq!(wrapped.to_string(), "comparison verification failed");
    assert!(
        wrapped
            .source()
            .unwrap()
            .downcast_ref::<Error>()
            .is_some_and(|error| matches!(error, Error::Integrity(_)))
    );
}
#[test]
fn nested_duration_budgets_preserve_exhaustion_and_never_widen_native_audit_time() {
    assert_eq!(
        remaining_budget(Duration::from_secs(10), Duration::from_secs(4)).unwrap(),
        Duration::from_secs(6)
    );
    assert!(remaining_budget(Duration::from_secs(10), Duration::from_secs(10)).is_err());
    assert!(remaining_budget(Duration::from_secs(10), Duration::from_secs(11)).is_err());
    assert!(remaining_budget(Duration::ZERO, Duration::ZERO).is_err());
    let base = MaintenanceLimits {
        max_duration: Duration::from_secs(20),
        rebase_audit: gitb_core::RebaseAuditLimits {
            max_duration: Duration::from_secs(3),
            ..gitb_core::RebaseAuditLimits::default()
        },
        ..MaintenanceLimits::default()
    };
    let remaining =
        maintenance_budget(base, Duration::from_secs(1), Duration::from_secs(6)).unwrap();
    assert_eq!(remaining.max_duration, Duration::from_secs(6));
    assert_eq!(remaining.rebase_audit.max_duration, Duration::from_secs(2));
    let expired = maintenance_budget(base, Duration::from_secs(4), Duration::from_secs(6)).unwrap();
    assert_eq!(expired.max_duration, Duration::from_secs(6));
    assert_eq!(expired.rebase_audit.max_duration, Duration::ZERO);
}

#[test]
fn finished_output_synchronizes_explicit_truncation_with_actual_completion() {
    for complete in [false, true] {
        let mut output = Output::new();
        output.complete = complete;
        output.truncated = complete; // Deliberately inconsistent internal state.
        output.stop_reason = if complete {
            "complete"
        } else {
            "comparison_limit"
        };
        let value = finish(output, usize::MAX).unwrap();
        assert_eq!(value["complete"], complete);
        assert_eq!(value["truncated"], !complete);
    }
}

#[test]
fn source_and_target_debit_the_same_original_typed_and_maintenance_clocks() {
    let base = MaintenanceLimits {
        max_duration: Duration::from_secs(30),
        rebase_audit: gitb_core::RebaseAuditLimits {
            max_duration: Duration::from_secs(7),
            ..gitb_core::RebaseAuditLimits::default()
        },
        ..MaintenanceLimits::default()
    };
    // Path/open setup consumed three seconds; source verification then used two.
    let source = maintenance_budget(base, Duration::from_secs(3), Duration::from_secs(27)).unwrap();
    let target = maintenance_budget(base, Duration::from_secs(5), Duration::from_secs(25)).unwrap();
    assert_eq!(source.max_duration, Duration::from_secs(27));
    assert_eq!(source.rebase_audit.max_duration, Duration::from_secs(4));
    assert_eq!(target.max_duration, Duration::from_secs(25));
    assert_eq!(target.rebase_audit.max_duration, Duration::from_secs(2));
    // Target uses original elapsed, not an already reduced source allowance.
    assert_eq!(base.rebase_audit.max_duration, Duration::from_secs(7));
}

#[test]
fn exhausted_typed_time_remains_zero_but_exhausted_maintenance_refuses() {
    let base = MaintenanceLimits {
        max_duration: Duration::from_secs(9),
        rebase_audit: gitb_core::RebaseAuditLimits {
            max_duration: Duration::from_secs(7),
            ..gitb_core::RebaseAuditLimits::default()
        },
        ..MaintenanceLimits::default()
    };
    for elapsed in [7, 8] {
        let actual =
            maintenance_budget(base, Duration::from_secs(elapsed), Duration::from_secs(30))
                .unwrap();
        assert_eq!(actual.max_duration, Duration::from_secs(9 - elapsed));
        assert_eq!(actual.rebase_audit.max_duration, Duration::ZERO);
    }
    for elapsed in [9, 10] {
        assert!(matches!(
            maintenance_budget(base, Duration::from_secs(elapsed), Duration::from_secs(30)),
            Err(Error::Limit(_))
        ));
    }
}

#[test]
fn serialization_expiry_relabels_completion_and_refits_the_exact_success_cap() {
    let project = ProjectId::from_bytes([227; 16]);
    let mut output = Output::new();
    output.complete = true;
    output.stop_reason = "complete";
    output.rows.push(redacted(
        project,
        &source_row(ReplicaInventoryKey::Reference("private/name".into())),
    ));
    output.recount();
    let cap = success_bytes(&output).unwrap();
    let checked = std::cell::Cell::new(false);
    let value = finish_observed(output, cap, || {
        checked.set(true);
        true
    })
    .unwrap();
    assert!(checked.get());
    assert_eq!(value["complete"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["stop_reason"], "global_time_limit");
    assert_eq!(value["rows"].as_array().unwrap().len(), 0);
    assert_eq!(value["counts"]["source_only"], 0);
    assert!(wire(value).len() <= cap);
    let not_checked = std::cell::Cell::new(false);
    assert!(
        finish_observed(Output::new(), 1, || {
            not_checked.set(true);
            false
        })
        .is_err()
    );
    assert!(
        !not_checked.get(),
        "failed framing does not claim a serialized result"
    );
}
