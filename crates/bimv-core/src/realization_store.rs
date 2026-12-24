// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic local realization of exact signed opaque-edit intent.
//! This local profile never creates shared admission or infers semantic edges.
use crate::identity::{action::Operation, dossier::PresentedPolicyDecision, policy::TrustAnchor};
use crate::native_write::NativeWrite;
pub use crate::realization_data::SignedEditRequest;
use crate::{ActionId, BranchId, ContentId, TransactionId};
use redb::TableDefinition;
use serde::{Deserialize, Serialize};

pub(crate) const BRANCH_IDENTITIES: TableDefinition<&str, &[u8]> =
    TableDefinition::new("branch_identities");
pub(crate) const EDIT_DESCRIPTORS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("edit_descriptors");
pub(crate) const EDIT_RESOURCES: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("edit_resources");
pub(crate) const EDIT_REALIZATIONS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("edit_realizations");
pub(crate) const REALIZATION_TX: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("realization_transactions");
pub(crate) const MAX_REALIZATION_JSON_BYTES: usize = 4096;
pub const REALIZATION_PROFILE: u16 = 1;

pub struct RealizationContext<'a> {
    pub anchor: &'a TrustAnchor,
    pub remembered_policy: Option<ContentId>,
    pub expected_policy: ContentId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalRealization {
    pub profile: u16,
    pub signed_content: ContentId,
    pub descriptor_id: ContentId,
    pub request: ContentId,
    pub transaction: TransactionId,
    pub branch: BranchId,
    pub revision: ContentId,
    pub realized_policy: ContentId,
}

#[derive(Clone, Debug, Serialize)]
pub struct RealizationReceipt {
    pub action: ActionId,
    pub signed_content: ContentId,
    pub descriptor_id: ContentId,
    pub revision: ContentId,
    pub realized_policy: ContentId,
    pub presented_policy: ContentId,
    pub presented_policy_decision: PresentedPolicyDecision,
    pub durability: &'static str,
    pub model_applied: bool,
    pub declared_content_closure_verified: bool,
    pub semantic_dependencies_inferred: bool,
    pub shared_admission: bool,
    pub replayed: bool,
}

use crate::codec;
use crate::edit::{ReadExpectation, Resource};
use crate::realization_data::{BranchBinding, EditDescriptor};
use crate::repository::{META, OBJECTS, REFS, TRANSACTIONS, read_head};
use crate::tree::{self, Objects};
use crate::{DomainId, Error, Limits, ProjectId, Repository, Result, Revision};
use redb::{Durability, ReadableTable, ReadableTableMetadata};
use std::collections::BTreeSet;

const MAX_BRANCH_BINDINGS: usize = 100_000;
fn invalid(error: impl std::fmt::Display) -> Error {
    Error::Invalid(error.to_string())
}
fn integrity(error: impl std::fmt::Display) -> Error {
    Error::Integrity(error.to_string())
}
fn key(domain: DomainId, action: ActionId) -> [u8; 32] {
    let mut key = [0; 32];
    key[..16].copy_from_slice(domain.as_bytes());
    key[16..].copy_from_slice(action.as_bytes());
    key
}
fn binding_bytes(binding: &BranchBinding) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..16].copy_from_slice(binding.branch.as_bytes());
    bytes[16..].copy_from_slice(binding.domain.as_bytes());
    bytes
}
pub(crate) fn decode_realization(bytes: &[u8]) -> Result<LocalRealization> {
    if bytes.len() > MAX_REALIZATION_JSON_BYTES {
        return Err(Error::Limit("realization record bytes"));
    }
    let record: LocalRealization = serde_json::from_slice(bytes).map_err(integrity)?;
    if record.profile != REALIZATION_PROFILE
        || serde_json::to_vec(&record).map_err(integrity)? != bytes
    {
        return Err(Error::Integrity(
            "unsupported or noncanonical realization record".into(),
        ));
    }
    Ok(record)
}
fn require_realization(tx: &NativeWrite) -> Result<()> {
    if !crate::schema::write_profile(tx)?.has_realizations() {
        return Err(Error::Invalid(
            "signed realization requires an explicit format upgrade".into(),
        ));
    }
    Ok(())
}
fn binding_check(tx: &NativeWrite, name: &str, branch: BranchId, domain: DomainId) -> Result<()> {
    let table = tx.open_table(BRANCH_IDENTITIES)?;
    let row = table
        .get(name)?
        .ok_or_else(|| Error::Invalid("branch identity is not bound".into()))?;
    let expected = binding_bytes(&BranchBinding {
        name: name.into(),
        branch,
        domain,
    });
    if row.value() != expected {
        return Err(Error::Invalid(
            "signed branch or authority does not match local binding".into(),
        ));
    }
    Ok(())
}
struct ExistingObjects<T> {
    table: T,
}
impl<T: ReadableTable<&'static [u8], &'static [u8]>> Objects for ExistingObjects<T> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        let row = self
            .table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        if ContentId::hash(row.value()) != id {
            return Err(Error::Integrity(
                "realization dependency hash mismatch".into(),
            ));
        }
        Ok(row.value().to_vec())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        let id = ContentId::hash(bytes);
        if self.get(id)? != bytes {
            return Err(Error::Integrity(
                "realization transition differs from stored content".into(),
            ));
        }
        Ok(id)
    }
}
fn revision_in<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: &T,
    id: ContentId,
) -> Result<Revision> {
    let row = table
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    if ContentId::hash(row.value()) != id {
        return Err(Error::Integrity(
            "realization revision hash mismatch".into(),
        ));
    }
    Revision::decode(row.value())
}
fn check_reads<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: T,
    project: ProjectId,
    parent: Option<ContentId>,
    reads: &[ReadExpectation],
    dag: bool,
) -> Result<()> {
    let root = match parent {
        None => None,
        Some(id) => {
            let revision = crate::merge_store::envelope(&table, id, dag)?;
            if revision.project() != project {
                return Err(Error::Integrity("foreign realization base".into()));
            }
            revision.root()
        }
    };
    let mut store = ExistingObjects { table };
    for read in reads {
        if tree::get(&mut store, root, read.element)? != read.expected {
            return Err(Error::Precondition(read.element.to_string()));
        }
    }
    Ok(())
}

/// Verify a deterministic transition using the immutable intermediate objects
/// retained by the native writer. No project objects are inserted or mutated.
pub(crate) fn verify_transition<T: ReadableTable<&'static [u8], &'static [u8]>>(
    table: T,
    project: ProjectId,
    request: &crate::CommitRequest,
    reads: &[ReadExpectation],
    result: &Revision,
    dag: bool,
) -> Result<()> {
    if result.project != project
        || result.transaction != request.transaction
        || result.parent != request.expected_head
        || result.message != request.message
        || result.request
            != ContentId::hash(&crate::draft::request_bytes(
                project,
                request,
                Limits::default(),
            )?)
    {
        return Err(Error::Integrity(
            "realization revision context mismatch".into(),
        ));
    }
    let mut store = ExistingObjects { table };
    let mut root = match request.expected_head {
        None => None,
        Some(id) => {
            let parent = crate::merge_store::envelope(&store.table, id, dag)?;
            if parent.project() != project {
                return Err(Error::Integrity("foreign realization base".into()));
            }
            parent.root()
        }
    };
    for read in reads {
        if tree::get(&mut store, root, read.element)? != read.expected {
            return Err(Error::Integrity(
                "realization read precondition mismatch".into(),
            ));
        }
    }
    let empty = root.is_none();
    let mut initial = Vec::new();
    let mut shape_budget = tree::EditBudget::default();
    for change in &request.changes {
        let value = match &change.value {
            None => None,
            Some(value) => {
                let mut bytes = codec::header(codec::BLOB);
                bytes.extend_from_slice(value);
                Some(store.put(&bytes)?)
            }
        };
        if empty {
            if let Some(id) = value {
                initial.push((change.element, id));
            }
        } else {
            root =
                tree::set_with_budget(&mut store, root, change.element, value, &mut shape_budget)?;
        }
    }
    if empty {
        root = tree::build(&mut store, &initial)?;
    }
    if root != result.root {
        return Err(Error::Integrity(
            "realization model result does not match signed edit".into(),
        ));
    }
    Ok(())
}

impl Repository {
    pub fn enable_signed_realization(&self, bindings: &[BranchBinding]) -> Result<()> {
        self.check_storage_health()?;
        if bindings.len() > MAX_BRANCH_BINDINGS {
            return Err(Error::Limit("branch identity count"));
        }
        let mut names = BTreeSet::new();
        let mut identifiers = BTreeSet::new();
        for binding in bindings {
            binding.validate()?;
            if !names.insert(&binding.name) || !identifiers.insert(binding.branch) {
                return Err(Error::Invalid(
                    "branch names and identities must be unique".into(),
                ));
            }
        }
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        let profile = crate::schema::write_profile(&tx)?;
        if !profile.has_journal() {
            return Err(Error::Invalid(
                "enable and configure the authority journal first".into(),
            ));
        }
        {
            let refs = tx.open_table(REFS)?;
            let anchors = tx.open_table(crate::authority_store::ANCHORS)?;
            if refs.len()? != bindings.len() as u64 {
                return Err(Error::Invalid(
                    "upgrade requires an identity for every existing branch".into(),
                ));
            }
            for binding in bindings {
                if refs.get(binding.name.as_str())?.is_none() {
                    return Err(Error::BranchMissing(binding.name.clone()));
                }
                if anchors.get(binding.domain.as_bytes().as_slice())?.is_none() {
                    return Err(Error::Invalid(
                        "branch authority domain is not registered".into(),
                    ));
                }
            }
        }
        if profile.has_realizations() {
            let table = tx.open_table(BRANCH_IDENTITIES)?;
            if table.len()? != bindings.len() as u64 {
                return Err(Error::Integrity("branch binding inventory mismatch".into()));
            }
            for binding in bindings {
                if table
                    .get(binding.name.as_str())?
                    .as_ref()
                    .map(|row| row.value())
                    != Some(binding_bytes(binding).as_slice())
                {
                    return Err(Error::Invalid(
                        "existing branch identity cannot be rebound".into(),
                    ));
                }
            }
            return Ok(());
        }
        {
            let mut table = tx.open_table(BRANCH_IDENTITIES)?;
            for binding in bindings {
                table.insert(binding.name.as_str(), binding_bytes(binding).as_slice())?;
            }
        }
        tx.open_table(EDIT_DESCRIPTORS)?;
        tx.open_table(EDIT_RESOURCES)?;
        tx.open_table(EDIT_REALIZATIONS)?;
        tx.open_table(REALIZATION_TX)?;
        tx.open_table(META)?.insert(
            "format",
            profile
                .with_base(crate::schema::Profile::Realization)
                .marker(),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn create_branch_with_identity(
        &self,
        binding: BranchBinding,
        from: Option<ContentId>,
    ) -> Result<()> {
        self.check_storage_health()?;
        binding.validate()?;
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_realization(&tx)?;
        if tx
            .open_table(crate::authority_store::ANCHORS)?
            .get(binding.domain.as_bytes().as_slice())?
            .is_none()
        {
            return Err(Error::Invalid(
                "branch authority domain is not registered".into(),
            ));
        }
        if let Some(id) = from {
            let revision = crate::merge_store::envelope(
                &tx.open_table(OBJECTS)?,
                id,
                crate::schema::write_profile(&tx)?.has_dag(),
            )?;
            if revision.project() != self.project {
                return Err(Error::Integrity("foreign branch revision".into()));
            }
        }
        {
            let mut refs = tx.open_table(REFS)?;
            let mut identities = tx.open_table(BRANCH_IDENTITIES)?;
            if refs.get(binding.name.as_str())?.is_some() {
                return Err(Error::BranchExists(binding.name));
            }
            if identities.len()? >= MAX_BRANCH_BINDINGS as u64 {
                return Err(Error::Limit("branch identity count"));
            }
            for row in identities.iter()? {
                let (_, value) = row?;
                if value.value().len() != 32 {
                    return Err(Error::Integrity("invalid branch identity record".into()));
                }
                if &value.value()[..16] == binding.branch.as_bytes() {
                    return Err(Error::Invalid("branch identity is already bound".into()));
                }
            }
            refs.insert(
                binding.name.as_str(),
                from.as_ref()
                    .map(|id| id.as_bytes().as_slice())
                    .unwrap_or(&[]),
            )?;
            identities.insert(binding.name.as_str(), binding_bytes(&binding).as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn realize_edit(
        &self,
        context: RealizationContext<'_>,
        request: &SignedEditRequest,
    ) -> Result<RealizationReceipt> {
        self.check_storage_health()?;
        let limits = Limits::default();
        let package = &request.package;
        let action = &request.action;
        let descriptor = EditDescriptor::from_package(package, limits)?;
        let descriptor_bytes = descriptor.canonical_bytes()?;
        let descriptor_id = descriptor.content_id()?;
        let intent = package.edit_intent(limits)?;
        match &action.body.operation {
            Operation::Edit(signed) if *signed == intent => {}
            _ => {
                return Err(Error::Invalid(
                    "realization requires the exact signed opaque edit intent".into(),
                ));
            }
        }
        if package.project != self.project
            || action.body.project != self.project
            || action.body.domain != context.anchor.domain()
        {
            return Err(Error::Invalid(
                "signed realization project or authority mismatch".into(),
            ));
        }
        let signed_content = action.content_id().map_err(invalid)?;
        let resource_bytes = package
            .resources
            .iter()
            .map(|resource| {
                let bytes = resource.canonical_bytes()?;
                Ok((ContentId::hash(&bytes), bytes))
            })
            .collect::<Result<Vec<_>>>()?;
        let action_key = key(action.body.domain, action.body.id);
        let mut tx = self.db.begin_write()?;
        tx.set_durability(Durability::Immediate)?;
        require_realization(&tx)?;
        let profile = crate::schema::write_profile(&tx)?;
        crate::ref_namespace::ensure_model_write(&tx, profile, package.request.transaction)?;
        let mut authority =
            self.authority_in_transaction(&tx, context.anchor, context.remembered_policy)?;
        binding_check(
            &tx,
            &package.request.branch,
            package.branch,
            action.body.domain,
        )?;
        let old = tx
            .open_table(EDIT_REALIZATIONS)?
            .get(action_key.as_slice())?
            .map(|row| row.value().to_vec());
        let record;
        let mut checked_decision = None;
        let replayed = old.is_some();
        if let Some(bytes) = old {
            record = decode_realization(&bytes)?;
            if record.signed_content != signed_content
                || record.descriptor_id != descriptor_id
                || record.request != intent.change_set
                || record.transaction != package.request.transaction
                || record.branch != package.branch
            {
                return Err(Error::Invalid(
                    "realization identity was reused for different content".into(),
                ));
            }
            let retained = authority.retained(&tx, action)?.ok_or_else(|| {
                Error::Integrity("realization has no original signed action".into())
            })?;
            if authority.sequence(retained.retained_policy)?
                > authority.sequence(record.realized_policy)?
            {
                return Err(Error::Integrity(
                    "realization precedes retained action".into(),
                ));
            }
            authority.verify_realized(&tx, action, record.realized_policy)?;
            {
                let descriptors = tx.open_table(EDIT_DESCRIPTORS)?;
                if descriptors
                    .get(descriptor_id.as_bytes().as_slice())?
                    .as_ref()
                    .map(|row| row.value())
                    != Some(descriptor_bytes.as_slice())
                {
                    return Err(Error::Integrity(
                        "realization descriptor preimage is missing or changed".into(),
                    ));
                }
                let resources = tx.open_table(EDIT_RESOURCES)?;
                for (id, bytes) in &resource_bytes {
                    if resources
                        .get(id.as_bytes().as_slice())?
                        .as_ref()
                        .map(|row| row.value())
                        != Some(bytes.as_slice())
                    {
                        return Err(Error::Integrity(
                            "realization resource preimage is missing or changed".into(),
                        ));
                    }
                }
                if tx
                    .open_table(REALIZATION_TX)?
                    .get(record.transaction.as_bytes().as_slice())?
                    .as_ref()
                    .map(|row| row.value())
                    != Some(action_key.as_slice())
                {
                    return Err(Error::Integrity(
                        "realization transaction index mismatch".into(),
                    ));
                }
                let mut expected = record.request.as_bytes().to_vec();
                expected.extend_from_slice(record.revision.as_bytes());
                if tx
                    .open_table(TRANSACTIONS)?
                    .get(record.transaction.as_bytes().as_slice())?
                    .as_ref()
                    .map(|row| row.value())
                    != Some(expected.as_slice())
                {
                    return Err(Error::Integrity(
                        "realization legacy receipt mismatch".into(),
                    ));
                }
            }
            let revision = revision_in(&tx.open_table(OBJECTS)?, record.revision)?;
            verify_transition(
                tx.open_table(OBJECTS)?,
                self.project,
                &package.request,
                &package.reads,
                &revision,
                crate::schema::write_profile(&tx)?.has_dag(),
            )?;
        } else {
            if authority.head() != context.expected_policy {
                return Err(Error::HeadChanged);
            }
            let decision = authority.decision(&tx, action)?;
            if !matches!(decision, PresentedPolicyDecision::Eligible { .. }) {
                return Err(Error::Invalid(
                    "credential is not eligible for first realization at the presented policy"
                        .into(),
                ));
            }
            checked_decision = Some(decision);
            authority.require_action_device(&tx, action)?;
            authority.retained(&tx, action)?;
            if tx
                .open_table(TRANSACTIONS)?
                .get(package.request.transaction.as_bytes().as_slice())?
                .is_some()
                || tx
                    .open_table(REALIZATION_TX)?
                    .get(package.request.transaction.as_bytes().as_slice())?
                    .is_some()
            {
                return Err(Error::TransactionReused);
            }
            {
                let refs = tx.open_table(REFS)?;
                let row = refs
                    .get(package.request.branch.as_str())?
                    .ok_or_else(|| Error::BranchMissing(package.request.branch.clone()))?;
                if read_head(row.value())? != package.request.expected_head {
                    return Err(Error::HeadChanged);
                }
            }
            check_reads(
                tx.open_table(OBJECTS)?,
                self.project,
                package.request.expected_head,
                &package.reads,
                crate::schema::write_profile(&tx)?.has_dag(),
            )?;
            {
                let mut resources = tx.open_table(EDIT_RESOURCES)?;
                for (id, bytes) in &resource_bytes {
                    if let Some(old) = resources.get(id.as_bytes().as_slice())? {
                        if old.value() != bytes {
                            return Err(Error::Integrity(
                                "resource collision or corruption".into(),
                            ));
                        }
                    } else {
                        resources.insert(id.as_bytes().as_slice(), bytes.as_slice())?;
                    }
                }
            }
            let mut shape_budget = tree::EditBudget::default();
            let draft = self.draft_in_transaction(
                &tx,
                &package.request,
                intent.change_set,
                &mut shape_budget,
            )?;
            if draft.replayed {
                return Err(Error::Integrity(
                    "draft retry cannot become an original signed realization".into(),
                ));
            }
            {
                let mut descriptors = tx.open_table(EDIT_DESCRIPTORS)?;
                if let Some(old) = descriptors.get(descriptor_id.as_bytes().as_slice())? {
                    if old.value() != descriptor_bytes {
                        return Err(Error::Integrity(
                            "descriptor collision or corruption".into(),
                        ));
                    }
                } else {
                    descriptors.insert(
                        descriptor_id.as_bytes().as_slice(),
                        descriptor_bytes.as_slice(),
                    )?;
                }
            }
            authority.retain(&tx, action)?;
            record = LocalRealization {
                profile: REALIZATION_PROFILE,
                signed_content,
                descriptor_id,
                request: intent.change_set,
                transaction: package.request.transaction,
                branch: package.branch,
                revision: draft.revision,
                realized_policy: authority.head(),
            };
            let bytes = serde_json::to_vec(&record).map_err(invalid)?;
            if bytes.len() > MAX_REALIZATION_JSON_BYTES {
                return Err(Error::Limit("realization record bytes"));
            }
            tx.open_table(EDIT_REALIZATIONS)?
                .insert(action_key.as_slice(), bytes.as_slice())?;
            tx.open_table(REALIZATION_TX)?.insert(
                record.transaction.as_bytes().as_slice(),
                action_key.as_slice(),
            )?;
        }
        let decision = match checked_decision {
            Some(decision) => decision,
            None => authority.decision(&tx, action)?,
        };
        let receipt = RealizationReceipt {
            action: action.body.id,
            signed_content,
            descriptor_id,
            revision: record.revision,
            realized_policy: record.realized_policy,
            presented_policy: authority.head(),
            presented_policy_decision: decision,
            durability: "local-durable-realization",
            model_applied: true,
            declared_content_closure_verified: true,
            semantic_dependencies_inferred: false,
            shared_admission: false,
            replayed,
        };
        if !replayed {
            tx.commit()?;
        }
        authority.finish();
        Ok(receipt)
    }

    /// Public stored evidence only; caller trust is not established by retrieval.
    pub fn realization(&self, domain: DomainId, action: ActionId) -> Result<LocalRealization> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        let profile = crate::schema::read_profile(&tx)?;
        if !profile.has_realizations() {
            return Err(Error::Invalid("realization format required".into()));
        }
        let table = tx.open_table(EDIT_REALIZATIONS)?;
        let row = table
            .get(key(domain, action).as_slice())?
            .ok_or_else(|| Error::Invalid("realization does not exist".into()))?;
        let realized = decode_realization(row.value())?;
        crate::ref_namespace::ensure_model_read(&tx, profile, realized.transaction)
            .map_err(crate::ref_namespace::retained_error)?;
        Ok(realized)
    }
    pub fn edit_descriptor(&self, id: ContentId) -> Result<EditDescriptor> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        if !crate::schema::read_profile(&tx)?.has_realizations() {
            return Err(Error::Invalid("realization format required".into()));
        }
        let table = tx.open_table(EDIT_DESCRIPTORS)?;
        let row = table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let descriptor = EditDescriptor::decode(row.value())?;
        if descriptor.content_id()? != id {
            return Err(Error::Integrity("descriptor hash mismatch".into()));
        }
        Ok(descriptor)
    }
    pub fn edit_resource(&self, id: ContentId) -> Result<Resource> {
        self.check_storage_health()?;
        let tx = self.db.begin_read()?;
        if !crate::schema::read_profile(&tx)?.has_realizations() {
            return Err(Error::Invalid("realization format required".into()));
        }
        let table = tx.open_table(EDIT_RESOURCES)?;
        let row = table
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        if ContentId::hash(row.value()) != id {
            return Err(Error::Integrity("resource hash mismatch".into()));
        }
        Resource::from_canonical_bytes(row.value())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{EditPackage, ResourceKind};
    use crate::identity::{
        action::{ACTION_VERSION, ActionBody, CANONICAL_PROFILE, SigningIntent, sign_action},
        crypto::{MemorySigner, Signer},
        policy::{ControlChange, Permission, PolicyState, SignedControlRecord, Subject},
    };
    use crate::{Change, CommitRequest, ElementId, NodeId, SessionId, UserId};
    struct Fixture {
        _directory: tempfile::TempDir,
        repo: Repository,
        anchor: TrustAnchor,
        policy: PolicyState,
        root: MemorySigner,
        user: MemorySigner,
        branch: BranchBinding,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let repo = Repository::create(
                directory.path().join("repo"),
                ProjectId::from_bytes([1; 16]),
            )
            .unwrap();
            repo.enable_authority_journal().unwrap();
            let root = MemorySigner::from_seed([2; 32]);
            let user = MemorySigner::from_seed([4; 32]);
            let anchor = TrustAnchor::new(
                repo.project(),
                DomainId::from_bytes([3; 16]),
                root.public_key(),
            );
            repo.register_authority(anchor.clone()).unwrap();
            let mut policy = PolicyState::new(anchor.clone());
            let control = policy.prepare_control(
                ControlChange::Enroll {
                    subject: Subject::User(UserId::from_bytes([5; 16])),
                    public_key: user.public_key(),
                    permissions: vec![Permission::Edit],
                },
                root.public_key().credential_id(),
            );
            let confirmation = control.digest().unwrap();
            let mut root = root;
            let signed =
                SignedControlRecord::sign_record(control, &mut root, confirmation).unwrap();
            repo.append_control(&anchor, policy.head(), signed.clone())
                .unwrap();
            policy.apply(signed).unwrap();
            let branch = BranchBinding {
                name: "main".into(),
                branch: BranchId::from_bytes([6; 16]),
                domain: anchor.domain(),
            };
            repo.enable_signed_realization(std::slice::from_ref(&branch))
                .unwrap();
            Self {
                _directory: directory,
                repo,
                anchor,
                policy,
                root,
                user,
                branch,
            }
        }
        fn context(&self) -> RealizationContext<'_> {
            RealizationContext {
                anchor: &self.anchor,
                remembered_policy: Some(self.policy.head()),
                expected_policy: self.policy.head(),
            }
        }
        fn request(&mut self, tag: u8, value: &[u8]) -> SignedEditRequest {
            let head = self.repo.head("main").unwrap();
            let element = ElementId::from_bytes([1; 16]);
            let expected = head
                .and_then(|revision| self.repo.value(revision, element).unwrap())
                .map(|bytes| Repository::blob_id(&bytes));
            let package = EditPackage {
                project: self.repo.project(),
                branch: self.branch.branch,
                request: CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes([tag; 16]),
                    expected_head: head,
                    changes: vec![Change {
                        element,
                        expected,
                        value: Some(value.to_vec()),
                    }],
                    message: "Signed opaque edit".into(),
                },
                reads: vec![ReadExpectation { element, expected }],
                resources: vec![Resource {
                    kind: ResourceKind::Blob,
                    bytes: b"shared resource".to_vec(),
                    dependencies: vec![],
                }],
            };
            let body = ActionBody {
                version: ACTION_VERSION,
                profile: CANONICAL_PROFILE,
                project: package.project,
                domain: self.anchor.domain(),
                id: ActionId::from_bytes([tag + 100; 16]),
                actor: Subject::User(UserId::from_bytes([5; 16])),
                credential: self.user.public_key().credential_id(),
                node: NodeId::from_bytes([7; 16]),
                session: SessionId::from_bytes([8; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
            };
            let action = sign_action(body, &mut self.user, SigningIntent::Routine).unwrap();
            SignedEditRequest { action, package }
        }
        fn resign(&mut self, request: &mut SignedEditRequest) {
            let mut body = request.action.body.clone();
            body.operation =
                Operation::Edit(request.package.edit_intent(Limits::default()).unwrap());
            request.action = sign_action(body, &mut self.user, SigningIntent::Routine).unwrap();
        }
        fn revoke(&mut self) -> SignedControlRecord {
            let control = self.policy.prepare_control(
                ControlChange::Revoke {
                    credential: self.user.public_key().credential_id(),
                },
                self.root.public_key().credential_id(),
            );
            let confirmation = control.digest().unwrap();
            let signed =
                SignedControlRecord::sign_record(control, &mut self.root, confirmation).unwrap();
            self.repo
                .append_control(&self.anchor, self.policy.head(), signed.clone())
                .unwrap();
            self.policy.apply(signed.clone()).unwrap();
            signed
        }
    }

    #[test]
    fn uncertain_storage_cannot_acknowledge_an_exact_signed_realization_retry() {
        let mut f = Fixture::new();
        let request = f.request(9, b"retained edit");
        f.repo.realize_edit(f.context(), &request).unwrap();
        let captures = f.repo.db.capture_count();
        f.repo.db.force_uncertain_for_test();
        assert!(matches!(
            f.repo.realize_edit(f.context(), &request),
            Err(Error::StorageUncertain(_))
        ));
        assert!(matches!(
            f.repo
                .realization(request.action.body.domain, request.action.body.id),
            Err(Error::StorageUncertain(_))
        ));
        assert_eq!(f.repo.db.capture_count(), captures);
    }

    #[test]
    fn signed_profile_and_realization_use_captured_writes_without_replaying_mutations() {
        let mut f = Fixture::new();
        let profile_capture = f.repo.db.last_capture().unwrap();
        assert_eq!(profile_capture.creates, 5);
        assert_eq!(profile_capture.sets, 2);
        assert_eq!(
            f.repo.profile().unwrap(),
            crate::RepositoryProfile::SignedRealization
        );
        let before = f.repo.db.capture_count();
        let request = f.request(31, b"captured signed value");
        let signed_content = request.action.content_id().unwrap();
        let receipt = f.repo.realize_edit(f.context(), &request).unwrap();
        assert_eq!(f.repo.db.capture_count(), before + 1);
        let capture = f.repo.db.last_capture().unwrap();
        assert_eq!(capture.creates, 0);
        assert!(capture.sets > 0);
        assert_eq!(capture.records, capture.sets);
        assert_eq!(f.repo.head("main").unwrap(), Some(receipt.revision));
        assert_eq!(
            f.repo
                .value(receipt.revision, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"captured signed value".to_vec())
        );
        let retained = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        assert_eq!(retained.signed_content, signed_content);
        assert_eq!(retained.revision, receipt.revision);
        let replay = f.repo.realize_edit(f.context(), &request).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert_eq!(f.repo.db.capture_count(), before + 1);
    }

    #[test]
    fn signed_edit_is_atomic_attributed_evidence_with_independent_ids_and_dedup_resources() {
        let mut f = Fixture::new();
        let first = f.request(11, b"first");
        assert_ne!(
            first.action.body.id.as_bytes(),
            first.package.request.transaction.as_bytes()
        );
        let a = f.repo.realize_edit(f.context(), &first).unwrap();
        assert!(
            a.model_applied
                && a.declared_content_closure_verified
                && !a.shared_admission
                && !a.semantic_dependencies_inferred
        );
        assert_eq!(f.repo.head("main").unwrap(), Some(a.revision));
        assert_eq!(
            f.repo
                .value(a.revision, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"first".to_vec())
        );
        let second = f.request(12, b"second");
        let b = f.repo.realize_edit(f.context(), &second).unwrap();
        assert_eq!(
            f.repo
                .value(a.revision, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"first".to_vec())
        );
        assert_eq!(
            f.repo
                .value(b.revision, ElementId::from_bytes([1; 16]))
                .unwrap(),
            Some(b"second".to_vec())
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(EDIT_RESOURCES)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(EDIT_REALIZATIONS)
                .unwrap()
                .len()
                .unwrap(),
            2
        );
        assert_eq!(
            f.repo
                .edit_descriptor(a.descriptor_id)
                .unwrap()
                .request
                .transaction,
            first.package.request.transaction
        );
        let resource = &first.package.resources[0];
        assert_eq!(
            f.repo
                .edit_resource(resource.content_id().unwrap())
                .unwrap(),
            *resource
        );
    }

    #[test]
    fn exact_successful_retry_after_revocation_does_not_move_newer_head() {
        let mut f = Fixture::new();
        let first = f.request(11, b"first");
        let a = f.repo.realize_edit(f.context(), &first).unwrap();
        let second = f.request(12, b"second");
        let b = f.repo.realize_edit(f.context(), &second).unwrap();
        f.revoke();
        let replay = f.repo.realize_edit(f.context(), &first).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, a.revision);
        assert_eq!(replay.realized_policy, a.realized_policy);
        assert!(matches!(
            replay.presented_policy_decision,
            PresentedPolicyDecision::Denied { .. }
        ));
        assert_eq!(f.repo.head("main").unwrap(), Some(b.revision));
    }

    #[test]
    fn retained_proposal_is_not_a_realization_retry_after_revocation() {
        let mut f = Fixture::new();
        let request = f.request(11, b"value");
        f.repo
            .retain_action(&f.anchor, request.action.clone())
            .unwrap();
        f.revoke();
        assert!(f.repo.realize_edit(f.context(), &request).is_err());
        assert_eq!(f.repo.head("main").unwrap(), None);
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(EDIT_REALIZATIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }

    #[test]
    fn existing_unattributed_draft_cannot_be_relabelled_signed() {
        let mut f = Fixture::new();
        let request = f.request(11, b"draft");
        let draft = f.repo.commit(&request.package.request).unwrap();
        assert!(f.repo.realize_edit(f.context(), &request).is_err());
        assert_eq!(draft.attribution, "unattributed-draft");
        assert_eq!(f.repo.head("main").unwrap(), Some(draft.revision));
        assert!(
            f.repo
                .realization(f.anchor.domain(), request.action.body.id)
                .is_err()
        );
    }

    #[test]
    fn all_declared_reads_are_checked_before_any_payload_or_model_write() {
        let mut f = Fixture::new();
        let draft = f
            .repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([70; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"read-only dependency".to_vec()),
                }],
                message: "Existing dependency".into(),
            })
            .unwrap();
        let mut request = f.request(11, b"value");
        request.package.reads.push(ReadExpectation {
            element: ElementId::from_bytes([2; 16]),
            expected: None,
        });
        f.resign(&mut request);
        assert!(f.repo.realize_edit(f.context(), &request).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(draft.revision));
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(tx.open_table(EDIT_RESOURCES).unwrap().len().unwrap(), 0);
        assert_eq!(tx.open_table(EDIT_DESCRIPTORS).unwrap().len().unwrap(), 0);
        assert_eq!(
            tx.open_table(crate::authority_store::ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            0
        );
    }

    #[test]
    fn stale_head_policy_and_changed_preimages_fail_without_partial_realization() {
        let mut f = Fixture::new();
        let request = f.request(11, b"value");
        let wrong_policy = RealizationContext {
            anchor: &f.anchor,
            remembered_policy: None,
            expected_policy: ContentId::from_bytes([99; 32]),
        };
        assert!(f.repo.realize_edit(wrong_policy, &request).is_err());
        let mut altered = request.clone();
        altered.package.request.message.push('!');
        assert!(f.repo.realize_edit(f.context(), &altered).is_err());
        let first = f.repo.realize_edit(f.context(), &request).unwrap();
        let mut stale = request;
        stale.action.body.id = ActionId::from_bytes([77; 16]);
        stale.package.request.transaction = TransactionId::from_bytes([78; 16]);
        f.resign(&mut stale);
        assert!(f.repo.realize_edit(f.context(), &stale).is_err());
        assert_eq!(f.repo.head("main").unwrap(), Some(first.revision));
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(EDIT_REALIZATIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
    }

    #[test]
    fn branch_identity_migration_and_creation_reject_rebinding_aliases_and_unknown_domains() {
        let f = Fixture::new();
        f.repo
            .enable_signed_realization(std::slice::from_ref(&f.branch))
            .unwrap();
        let mut wrong = f.branch.clone();
        wrong.branch = BranchId::from_bytes([99; 16]);
        assert!(f.repo.enable_signed_realization(&[wrong]).is_err());
        let alias = BranchBinding {
            name: "alias".into(),
            ..f.branch.clone()
        };
        assert!(f.repo.create_branch_with_identity(alias, None).is_err());
        let unknown = BranchBinding {
            name: "other".into(),
            branch: BranchId::from_bytes([98; 16]),
            domain: DomainId::from_bytes([97; 16]),
        };
        assert!(f.repo.create_branch_with_identity(unknown, None).is_err());
        let valid = BranchBinding {
            name: "other".into(),
            branch: BranchId::from_bytes([98; 16]),
            domain: f.anchor.domain(),
        };
        f.repo.create_branch_with_identity(valid, None).unwrap();
        assert_eq!(f.repo.head("other").unwrap(), None);
        assert!(f.repo.create_branch("unbound", None).is_err());
        f.repo.enable_authority_journal().unwrap();
    }

    #[test]
    fn wrong_root_and_branch_mapping_never_authorize_realization() {
        let mut f = Fixture::new();
        let request = f.request(11, b"value");
        let wrong = TrustAnchor::new(
            f.anchor.project(),
            f.anchor.domain(),
            MemorySigner::from_seed([99; 32]).public_key(),
        );
        assert!(
            f.repo
                .realize_edit(
                    RealizationContext {
                        anchor: &wrong,
                        remembered_policy: None,
                        expected_policy: f.policy.head()
                    },
                    &request
                )
                .is_err()
        );
        let mut altered = request;
        altered.package.branch = BranchId::from_bytes([77; 16]);
        f.resign(&mut altered);
        assert!(f.repo.realize_edit(f.context(), &altered).is_err());
        assert_eq!(f.repo.head("main").unwrap(), None);
    }

    #[test]
    fn corrupted_resources_indices_and_realization_results_cannot_receive_retry_ack() {
        for target in 0..3 {
            let mut f = Fixture::new();
            let request = f.request(11, b"value");
            let receipt = f.repo.realize_edit(f.context(), &request).unwrap();
            let tx = f.repo.db.begin_write().unwrap();
            match target {
                0 => {
                    let id = request.package.resources[0].content_id().unwrap();
                    tx.open_table(EDIT_RESOURCES)
                        .unwrap()
                        .insert(id.as_bytes().as_slice(), b"bad".as_slice())
                        .unwrap();
                }
                1 => {
                    tx.open_table(REALIZATION_TX)
                        .unwrap()
                        .remove(request.package.request.transaction.as_bytes().as_slice())
                        .unwrap();
                }
                _ => {
                    let mut record = f
                        .repo
                        .realization(f.anchor.domain(), request.action.body.id)
                        .unwrap();
                    record.revision = ContentId::from_bytes([88; 32]);
                    tx.open_table(EDIT_REALIZATIONS)
                        .unwrap()
                        .insert(
                            key(f.anchor.domain(), request.action.body.id).as_slice(),
                            serde_json::to_vec(&record).unwrap().as_slice(),
                        )
                        .unwrap();
                }
            }
            tx.commit().unwrap();
            assert!(f.repo.realize_edit(f.context(), &request).is_err());
            assert_eq!(f.repo.head("main").unwrap(), Some(receipt.revision));
        }
    }

    #[test]
    fn remembered_checkpoint_applies_before_historical_realization_retry_ack() {
        let mut f = Fixture::new();
        let request = f.request(11, b"value");
        let receipt = f.repo.realize_edit(f.context(), &request).unwrap();
        let revoked = f.revoke();
        let remembered = f.policy.head();
        let mut control_key = [0; 24];
        control_key[..16].copy_from_slice(f.anchor.domain().as_bytes());
        control_key[16..].copy_from_slice(&revoked.record.sequence.to_be_bytes());
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(crate::authority_store::CONTROLS)
            .unwrap()
            .remove(control_key.as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.repo
                .realize_edit(
                    RealizationContext {
                        anchor: &f.anchor,
                        remembered_policy: Some(remembered),
                        expected_policy: remembered
                    },
                    &request
                )
                .is_err()
        );
        assert_eq!(f.repo.head("main").unwrap(), Some(receipt.revision));
    }

    #[test]
    fn transaction_and_action_reuse_cannot_create_a_second_realization() {
        let mut f = Fixture::new();
        let first = f.request(11, b"first");
        let original = f.repo.realize_edit(f.context(), &first).unwrap();
        let mut second = f.request(12, b"second");
        second.package.request.transaction = first.package.request.transaction;
        f.resign(&mut second);
        assert!(matches!(
            f.repo.realize_edit(f.context(), &second),
            Err(Error::TransactionReused)
        ));
        let mut second = f.request(13, b"changed");
        second.action.body.id = first.action.body.id;
        f.resign(&mut second);
        assert!(f.repo.realize_edit(f.context(), &second).is_err());
        assert!(matches!(
            f.repo.commit(&first.package.request),
            Err(Error::Invalid(message)) if message.contains("signed realization")
        ));
        assert_eq!(f.repo.head("main").unwrap(), Some(original.revision));
        assert_eq!(
            f.repo
                .db
                .begin_read()
                .unwrap()
                .open_table(EDIT_REALIZATIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
    }

    #[test]
    fn coherently_rewritten_result_and_receipts_still_fail_exact_retry() {
        let mut f = Fixture::new();
        let request = f.request(11, b"actual signed value");
        let original = f.repo.realize_edit(f.context(), &request).unwrap();
        let mut result = f.repo.revision(original.revision).unwrap();
        result.root = None;
        let bytes = result.encode();
        let forged_id = ContentId::hash(&bytes);
        let mut record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        record.revision = forged_id;
        let mut legacy = record.request.as_bytes().to_vec();
        legacy.extend_from_slice(forged_id.as_bytes());
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(OBJECTS)
            .unwrap()
            .insert(forged_id.as_bytes().as_slice(), bytes.as_slice())
            .unwrap();
        tx.open_table(EDIT_REALIZATIONS)
            .unwrap()
            .insert(
                key(f.anchor.domain(), request.action.body.id).as_slice(),
                serde_json::to_vec(&record).unwrap().as_slice(),
            )
            .unwrap();
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .insert(record.transaction.as_bytes().as_slice(), legacy.as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(matches!(
            f.repo.realize_edit(f.context(), &request),
            Err(Error::Integrity(_))
        ));
        assert_eq!(f.repo.head("main").unwrap(), Some(original.revision));
    }

    #[test]
    fn competing_signed_writers_publish_only_one_complete_result() {
        let mut f = Fixture::new();
        let first = f.request(11, b"first");
        let second = f.request(12, b"second");
        let repo = std::sync::Arc::new(f.repo);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let policy = f.policy.head();
        let handles = [first, second].map(|request| {
            let repo = repo.clone();
            let barrier = barrier.clone();
            let anchor = f.anchor.clone();
            std::thread::spawn(move || {
                barrier.wait();
                repo.realize_edit(
                    RealizationContext {
                        anchor: &anchor,
                        remembered_policy: Some(policy),
                        expected_policy: policy,
                    },
                    &request,
                )
            })
        });
        barrier.wait();
        let successes = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(Result::is_ok)
            .count();
        assert_eq!(successes, 1);
        let tx = repo.db.begin_read().unwrap();
        assert_eq!(tx.open_table(EDIT_REALIZATIONS).unwrap().len().unwrap(), 1);
        assert_eq!(
            tx.open_table(crate::authority_store::ACTIONS)
                .unwrap()
                .len()
                .unwrap(),
            1
        );
        assert_eq!(tx.open_table(REALIZATION_TX).unwrap().len().unwrap(), 1);
    }

    #[test]
    fn signed_profile_limits_are_fixed_independently_of_draft_configuration() {
        let mut f = Fixture::new();
        let request = f.request(11, b"signed value");
        f.repo
            .set_limits(Limits {
                max_commit_bytes: 1,
                ..Limits::default()
            })
            .unwrap();
        assert!(f.repo.realize_edit(f.context(), &request).is_ok());
        let mut request = f.request(12, b"value");
        request.package.request.message = "x".repeat(4097);
        assert!(f.repo.realize_edit(f.context(), &request).is_err());
    }

    #[test]
    fn signed_edit_on_real_dag_base_keeps_linear_signature_contract_and_exact_old_receipt() {
        use crate::{MaintenanceLimits, MergeCommitRequest, MergeParentLimits};
        let mut fixture = Fixture::new();
        let repo = Repository::create(
            fixture._directory.path().join("dag-base"),
            fixture.repo.project(),
        )
        .unwrap();
        let element = ElementId::from_bytes([1; 16]);
        let base = repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([30; 16]),
                expected_head: None,
                changes: vec![Change {
                    element,
                    expected: None,
                    value: Some(b"base".to_vec()),
                }],
                message: "DAG base".into(),
            })
            .unwrap()
            .revision;
        repo.create_branch("other", Some(base)).unwrap();
        let other = repo
            .commit(&CommitRequest {
                branch: "other".into(),
                transaction: TransactionId::from_bytes([31; 16]),
                expected_head: Some(base),
                changes: vec![Change {
                    element: ElementId::from_bytes([2; 16]),
                    expected: None,
                    value: Some(b"other".to_vec()),
                }],
                message: "Other parent".into(),
            })
            .unwrap()
            .revision;
        repo.upgrade_merge_dag(MaintenanceLimits::default())
            .unwrap();
        let merge = MergeCommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([32; 16]),
            expected_head: base,
            additional_parents: vec![other],
            changes: vec![],
            message: "Keep both histories".into(),
        };
        let proof = repo
            .prepare_merge_parents(base, &[other], MergeParentLimits::default())
            .unwrap();
        let merged = repo.commit_merge(&merge, &proof).unwrap().revision;
        drop(proof);
        repo.enable_authority_journal().unwrap();
        repo.register_authority(fixture.anchor.clone()).unwrap();
        let mut policy = PolicyState::new(fixture.anchor.clone());
        for record in fixture.policy.records() {
            repo.append_control(&fixture.anchor, policy.head(), record.clone())
                .unwrap();
            policy.apply(record.clone()).unwrap();
        }
        let other_binding = BranchBinding {
            name: "other".into(),
            branch: BranchId::from_bytes([17; 16]),
            domain: fixture.anchor.domain(),
        };
        repo.enable_signed_realization(&[fixture.branch.clone(), other_binding])
            .unwrap();
        fixture.repo = repo;
        let request = fixture.request(50, b"signed after DAG");
        assert_eq!(request.package.request.expected_head, Some(merged));
        let receipt = fixture
            .repo
            .realize_edit(fixture.context(), &request)
            .unwrap();
        let result = fixture.repo.revision(receipt.revision).unwrap();
        assert_eq!(result.parent, Some(merged));
        assert!(
            !fixture
                .repo
                .bounded_revision_envelope(receipt.revision)
                .unwrap()
                .is_merge()
        );
        assert_eq!(
            fixture
                .repo
                .bounded_revision_envelope(merged)
                .unwrap()
                .parents(),
            &[base, other]
        );
        let later = fixture
            .repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([60; 16]),
                expected_head: Some(receipt.revision),
                changes: vec![Change {
                    element: ElementId::from_bytes([3; 16]),
                    expected: None,
                    value: Some(vec![3]),
                }],
                message: "Later draft".into(),
            })
            .unwrap()
            .revision;
        let replay = fixture
            .repo
            .realize_edit(fixture.context(), &request)
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert_eq!(fixture.repo.head("main").unwrap(), Some(later));
        let report = fixture.repo.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(report.edit_realizations, 1);
        assert_eq!(report.merge_revisions, 1);
        let directory = tempfile::tempdir().unwrap();
        let backup = directory.path().join("signed.backup");
        fixture
            .repo
            .export_backup(&backup, MaintenanceLimits::default())
            .unwrap();
        let anchor = fixture.anchor.clone();
        let head = fixture.policy.head();
        drop(fixture);
        let (restored, _) = Repository::restore_backup(
            &backup,
            directory.path().join("restored"),
            None,
            MaintenanceLimits::default(),
        )
        .unwrap();
        let replay = restored
            .realize_edit(
                RealizationContext {
                    anchor: &anchor,
                    remembered_policy: Some(head),
                    expected_policy: head,
                },
                &request,
            )
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.revision, receipt.revision);
        assert_eq!(restored.head("main").unwrap(), Some(later));
        assert_eq!(
            restored
                .bounded_revision_envelope(merged)
                .unwrap()
                .parents(),
            &[base, other]
        );
        restored.verify(MaintenanceLimits::default()).unwrap();
    }
}
