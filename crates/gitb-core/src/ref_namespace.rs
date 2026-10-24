// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared model/reference-event transaction namespace predicates.
//!
//! Profile gates precede every optional-table access. Existing signed model
//! transactions may share their exact REALIZATION_TX secondary link; reference
//! events may share neither a model transaction nor even an orphan reverse row.
use crate::{
    Error, Result, TransactionId,
    native_write::NativeWrite,
    realization_store::REALIZATION_TX,
    repository::TRANSACTIONS,
    schema::{Profile, REF_EVENTS},
};
use redb::{ReadTransaction, ReadableTable};

pub(crate) fn ensure_model_read(
    tx: &ReadTransaction,
    profile: Profile,
    transaction: TransactionId,
) -> Result<()> {
    if profile.has_ref_events()
        && tx
            .open_table(REF_EVENTS)?
            .get(transaction.as_bytes().as_slice())?
            .is_some()
    {
        return Err(Error::TransactionReused);
    }
    Ok(())
}
pub(crate) fn ensure_model_write(
    tx: &NativeWrite,
    profile: Profile,
    transaction: TransactionId,
) -> Result<()> {
    if profile.has_ref_events()
        && tx
            .open_table(REF_EVENTS)?
            .get(transaction.as_bytes().as_slice())?
            .is_some()
    {
        return Err(Error::TransactionReused);
    }
    Ok(())
}
pub(crate) fn ensure_event_read(
    tx: &ReadTransaction,
    profile: Profile,
    transaction: TransactionId,
) -> Result<()> {
    if !profile.has_ref_events() {
        return Err(Error::Invalid(
            "reference events require an explicit operational capability".into(),
        ));
    }
    if tx
        .open_table(TRANSACTIONS)?
        .get(transaction.as_bytes().as_slice())?
        .is_some()
        || (profile.has_realizations()
            && tx
                .open_table(REALIZATION_TX)?
                .get(transaction.as_bytes().as_slice())?
                .is_some())
    {
        return Err(Error::TransactionReused);
    }
    Ok(())
}
pub(crate) fn ensure_event_write(
    tx: &NativeWrite,
    profile: Profile,
    transaction: TransactionId,
) -> Result<()> {
    if !profile.has_ref_events() {
        return Err(Error::Invalid(
            "reference events require an explicit operational capability".into(),
        ));
    }
    if tx
        .open_table(TRANSACTIONS)?
        .get(transaction.as_bytes().as_slice())?
        .is_some()
        || (profile.has_realizations()
            && tx
                .open_table(REALIZATION_TX)?
                .get(transaction.as_bytes().as_slice())?
                .is_some())
    {
        return Err(Error::TransactionReused);
    }
    Ok(())
}
/// A collision in retained storage is corruption; preserve every other error.
pub(crate) fn retained_error(error: Error) -> Error {
    match error {
        Error::TransactionReused => {
            Error::Integrity("reference-event/model transaction namespaces intersect".into())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_write::NativeDatabase;
    use redb::Database;

    fn transaction(mark: u8) -> TransactionId {
        TransactionId::from_bytes([mark; 16])
    }
    fn fixture() -> (tempfile::TempDir, NativeDatabase) {
        let directory = tempfile::tempdir().unwrap();
        let database = NativeDatabase::from_database(
            Database::create(directory.path().join("namespace.redb")).unwrap(),
        );
        (directory, database)
    }
    #[test]
    fn legacy_namespace_checks_do_not_create_optional_tables() {
        let (_directory, database) = fixture();
        let write = database.begin_write().unwrap();
        ensure_model_write(&write, Profile::Draft, transaction(1)).unwrap();
        assert!(ensure_event_write(&write, Profile::Draft, transaction(1)).is_err());
        assert_eq!(write.list_tables().unwrap().count(), 0);
        write.commit().unwrap();
        let read = database.begin_read().unwrap();
        ensure_model_read(&read, Profile::Draft, transaction(1)).unwrap();
        assert!(ensure_event_read(&read, Profile::Draft, transaction(1)).is_err());
        assert_eq!(read.list_tables().unwrap().count(), 0);
    }
    #[test]
    fn event_and_model_occupants_refuse_both_directions_before_replay() {
        let (_directory, database) = fixture();
        let write = database.begin_write().unwrap();
        write
            .open_table(REF_EVENTS)
            .unwrap()
            .insert(transaction(1).as_bytes().as_slice(), &[1])
            .unwrap();
        write
            .open_table(TRANSACTIONS)
            .unwrap()
            .insert(transaction(2).as_bytes().as_slice(), &[2])
            .unwrap();
        assert!(matches!(
            ensure_model_write(&write, Profile::RefDraft, transaction(1)),
            Err(Error::TransactionReused)
        ));
        assert!(matches!(
            ensure_event_write(&write, Profile::RefDraft, transaction(2)),
            Err(Error::TransactionReused)
        ));
        ensure_model_write(&write, Profile::RefDraft, transaction(2)).unwrap();
        ensure_event_write(&write, Profile::RefDraft, transaction(1)).unwrap();
        write.commit().unwrap();
        let read = database.begin_read().unwrap();
        assert!(matches!(
            ensure_model_read(&read, Profile::RefDraft, transaction(1)),
            Err(Error::TransactionReused)
        ));
        assert!(matches!(
            ensure_event_read(&read, Profile::RefDraft, transaction(2)),
            Err(Error::TransactionReused)
        ));
        ensure_model_read(&read, Profile::RefDraft, transaction(3)).unwrap();
        ensure_event_read(&read, Profile::RefDraft, transaction(3)).unwrap();
    }
    #[test]
    fn reverse_signed_occupancy_is_reserved_without_forbidding_model_sharing() {
        let (_directory, database) = fixture();
        let write = database.begin_write().unwrap();
        write.open_table(REF_EVENTS).unwrap();
        write
            .open_table(TRANSACTIONS)
            .unwrap()
            .insert(transaction(1).as_bytes().as_slice(), &[0; 64])
            .unwrap();
        // Presence predicates are independent of the signed verifier's exact
        // coherence checks. Both existing model+secondary and orphan reverse
        // occupants exclude reference events, not ordinary model identity.
        {
            let mut reverse = write.open_table(REALIZATION_TX).unwrap();
            reverse
                .insert(transaction(1).as_bytes().as_slice(), &[0; 32])
                .unwrap();
            reverse
                .insert(transaction(2).as_bytes().as_slice(), &[0; 32])
                .unwrap();
        }
        for transaction in [transaction(1), transaction(2)] {
            ensure_model_write(&write, Profile::RefRealization, transaction).unwrap();
            assert!(matches!(
                ensure_event_write(&write, Profile::RefRealization, transaction),
                Err(Error::TransactionReused)
            ));
        }
        write.commit().unwrap();
        let read = database.begin_read().unwrap();
        for transaction in [transaction(1), transaction(2)] {
            ensure_model_read(&read, Profile::RefRealization, transaction).unwrap();
            assert!(matches!(
                ensure_event_read(&read, Profile::RefRealization, transaction),
                Err(Error::TransactionReused)
            ));
        }
        assert!(matches!(
            retained_error(Error::TransactionReused),
            Error::Integrity(_)
        ));
        assert!(matches!(
            retained_error(Error::Missing(crate::ContentId::from_bytes([8; 32]))),
            Error::Missing(_)
        ));
    }
}
