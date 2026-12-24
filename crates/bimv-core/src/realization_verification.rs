// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full retained signed-edit structure, exact preimages, and model transitions.
//! Native object verification must precede this pass; authority replay follows
//! it to verify original signatures and eligibility at realization checkpoints.
use crate::{
    ActionId, ContentId, DomainId, Error, Limits, MaintenanceLimits, ProjectId, Result, Revision,
    authority_store::{ACTIONS, ANCHORS, decode_retained},
    codec,
    draft::branch_name,
    edit::{Resource, ResourceDependency, ResourceKind},
    identity::action::{EditIntent, Operation},
    realization_data::{EditDescriptor, ResourceMetadata},
    realization_store::{
        BRANCH_IDENTITIES, EDIT_DESCRIPTORS, EDIT_REALIZATIONS, EDIT_RESOURCES, LocalRealization,
        MAX_REALIZATION_JSON_BYTES, REALIZATION_TX,
    },
    repository::{OBJECTS, REFS, TRANSACTIONS},
    tree::{self, Objects},
};
use redb::{
    Database, Durability, ReadTransaction, ReadableTable, ReadableTableMetadata, TableDefinition,
};
use serde::Serialize;
use std::{collections::BTreeMap, time::Instant};

const RESOURCE_META: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("realization_resource_metadata");
const RESOURCE_STATE: TableDefinition<&[u8], u8> =
    TableDefinition::new("realization_resource_state");
const INTENTS: TableDefinition<&[u8], &[u8]> =
    TableDefinition::new("realization_descriptor_intents");
const BRANCH_IDS: TableDefinition<&[u8], &str> = TableDefinition::new("realization_branch_ids");

#[derive(Clone, Debug, Default, Serialize)]
pub struct RealizationVerificationReport {
    pub branches: u64,
    pub descriptors: u64,
    pub resources: u64,
    pub realizations: u64,
    pub reverse_transactions: u64,
    pub bytes: u64,
}

fn integrity(message: impl Into<String>) -> Error {
    Error::Integrity(message.into())
}
fn cid(bytes: &[u8]) -> Result<ContentId> {
    Ok(ContentId::from_bytes(bytes.try_into().map_err(|_| {
        integrity("invalid realization content key length")
    })?))
}
fn account(
    report: &mut RealizationVerificationReport,
    key: usize,
    value: usize,
    cap: u64,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<()> {
    limits.deadline(start)?;
    if value as u64 > cap {
        return Err(Error::Limit("realization value bytes"));
    }
    report.bytes = report
        .bytes
        .checked_add(key as u64)
        .and_then(|n| n.checked_add(value as u64))
        .ok_or(Error::Limit("realization aggregate bytes"))?;
    if report.bytes > limits.max_bytes {
        return Err(Error::Limit("realization aggregate bytes"));
    }
    Ok(())
}
fn kind_tag(kind: ResourceKind) -> u8 {
    match kind {
        ResourceKind::Blob => 1,
        ResourceKind::Manifest => 2,
    }
}
fn kind_from(tag: u8) -> Result<ResourceKind> {
    match tag {
        1 => Ok(ResourceKind::Blob),
        2 => Ok(ResourceKind::Manifest),
        _ => Err(integrity("invalid resource metadata kind")),
    }
}
fn encode_metadata(resource: &Resource) -> Vec<u8> {
    let mut bytes = vec![kind_tag(resource.kind)];
    bytes.extend_from_slice(&(resource.bytes.len() as u64).to_be_bytes());
    bytes.extend_from_slice(&(resource.dependencies.len() as u64).to_be_bytes());
    for dependency in &resource.dependencies {
        bytes.push(kind_tag(dependency.kind));
        bytes.extend_from_slice(dependency.id.as_bytes());
    }
    bytes
}
fn metadata_header(bytes: &[u8]) -> Result<(ResourceKind, u64, usize)> {
    if bytes.len() < 17 {
        return Err(integrity("truncated resource metadata"));
    }
    let kind = kind_from(bytes[0])?;
    let payload = u64::from_be_bytes(bytes[1..9].try_into().expect("length checked"));
    let count = usize::try_from(u64::from_be_bytes(
        bytes[9..17].try_into().expect("length checked"),
    ))
    .map_err(|_| Error::Limit("resource metadata address space"))?;
    if count.checked_mul(33).and_then(|n| n.checked_add(17)) != Some(bytes.len()) {
        return Err(integrity("invalid resource metadata length"));
    }
    Ok((kind, payload, count))
}
fn decode_metadata(bytes: &[u8]) -> Result<ResourceMetadata> {
    let (kind, payload_bytes, count) = metadata_header(bytes)?;
    let mut dependencies = Vec::with_capacity(count);
    for entry in bytes[17..].as_chunks::<33>().0 {
        dependencies.push(ResourceDependency {
            kind: kind_from(entry[0])?,
            id: cid(&entry[1..])?,
        });
    }
    Ok(ResourceMetadata {
        kind,
        payload_bytes,
        dependencies,
    })
}

fn verify_resource_graph(
    root: ContentId,
    metadata: &redb::Table<'_, &'static [u8], &'static [u8]>,
    states: &mut redb::Table<'_, &'static [u8], u8>,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<()> {
    if states
        .get(root.as_bytes().as_slice())?
        .is_some_and(|v| v.value() == 2)
    {
        return Ok(());
    }
    if limits.max_pending_work == 0 {
        return Err(Error::Limit("resource verification pending work"));
    }
    let mut stack = vec![(root, 0usize)];
    states.insert(root.as_bytes().as_slice(), 1)?;
    while let Some(&(id, index)) = stack.last() {
        limits.deadline(start)?;
        let row = metadata
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        let (_, _, count) = metadata_header(row.value())?;
        if index == count {
            states.insert(id.as_bytes().as_slice(), 2)?;
            stack.pop();
            continue;
        }
        let offset = 17 + index * 33;
        let kind = kind_from(row.value()[offset])?;
        let child = cid(&row.value()[offset + 1..offset + 33])?;
        let child_row = metadata
            .get(child.as_bytes().as_slice())?
            .ok_or(Error::Missing(child))?;
        if metadata_header(child_row.value())?.0 != kind {
            return Err(integrity("resource dependency kind mismatch"));
        }
        stack.last_mut().expect("nonempty stack").1 += 1;
        let state = states.get(child.as_bytes().as_slice())?.map(|v| v.value());
        match state {
            Some(1) => return Err(integrity("cyclic retained resource graph")),
            Some(2) => {}
            _ => {
                if stack.len() >= limits.max_pending_work {
                    return Err(Error::Limit("resource verification pending work"));
                }
                states.insert(child.as_bytes().as_slice(), 1)?;
                stack.push((child, 0));
            }
        }
    }
    Ok(())
}

pub(crate) fn decode_realization(bytes: &[u8]) -> Result<LocalRealization> {
    if bytes.len() > MAX_REALIZATION_JSON_BYTES {
        return Err(Error::Limit("realization record bytes"));
    }
    let value: LocalRealization = serde_json::from_slice(bytes)
        .map_err(|error| integrity(format!("invalid realization record: {error}")))?;
    if value.profile != 1
        || serde_json::to_vec(&value).map_err(|e| integrity(e.to_string()))? != bytes
    {
        return Err(integrity("unsupported or noncanonical realization record"));
    }
    Ok(value)
}

struct Overlay<'a> {
    source: &'a redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    generated: BTreeMap<ContentId, Vec<u8>>,
    bytes: u64,
    limits: MaintenanceLimits,
    start: Instant,
}
impl Objects for Overlay<'_> {
    fn get(&mut self, id: ContentId) -> Result<Vec<u8>> {
        self.limits.deadline(self.start)?;
        if let Some(bytes) = self.generated.get(&id) {
            return Ok(bytes.clone());
        }
        let value = self
            .source
            .get(id.as_bytes().as_slice())?
            .ok_or(Error::Missing(id))?;
        if value.value().len() as u64 > self.limits.max_object_bytes {
            return Err(Error::Limit("realization tree object bytes"));
        }
        if ContentId::hash(value.value()) != id {
            return Err(integrity("realization tree content hash mismatch"));
        }
        Ok(value.value().to_vec())
    }
    fn put(&mut self, bytes: &[u8]) -> Result<ContentId> {
        self.limits.deadline(self.start)?;
        let id = ContentId::hash(bytes);
        if let Some(old) = self.generated.get(&id) {
            if old != bytes {
                return Err(integrity("realization overlay collision"));
            }
            return Ok(id);
        }
        if self.generated.len() >= self.limits.max_pending_work {
            return Err(Error::Limit("realization overlay pending work"));
        }
        self.bytes = self
            .bytes
            .checked_add(bytes.len() as u64)
            .and_then(|total| total.checked_add(32))
            .ok_or(Error::Limit("realization overlay bytes"))?;
        // Exact owned IDs and canonical node bytes have a separate temporary
        // budget. Map overhead is additionally bounded by pending node count.
        if self.bytes > self.limits.max_scratch_bytes {
            return Err(Error::Limit("realization overlay bytes"));
        }
        self.generated.insert(id, bytes.to_vec());
        Ok(id)
    }
}
fn blob(
    objects: &redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    copy: bool,
) -> Result<Vec<u8>> {
    let bytes = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    let value = bytes.value();
    if value.get(..4) != Some(codec::header(codec::BLOB).as_slice()) {
        return Err(integrity("descriptor leaf is not an opaque blob"));
    }
    if copy && value.len().saturating_sub(4) > Limits::default().max_value_bytes {
        return Err(Error::Limit("signed realization element bytes"));
    }
    Ok(if copy { value[4..].to_vec() } else { vec![] })
}
fn revision(
    objects: &redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    project: ProjectId,
) -> Result<Revision> {
    let bytes = objects
        .get(id.as_bytes().as_slice())?
        .ok_or(Error::Missing(id))?;
    if ContentId::hash(bytes.value()) != id {
        return Err(integrity("realization revision hash mismatch"));
    }
    let revision = Revision::decode(bytes.value())?;
    if revision.project != project {
        return Err(integrity("foreign realization revision"));
    }
    Ok(revision)
}

fn model_revision(
    objects: &redb::ReadOnlyTable<&'static [u8], &'static [u8]>,
    id: ContentId,
    project: ProjectId,
    dag: bool,
) -> Result<crate::RevisionEnvelope> {
    let revision = crate::merge_store::envelope(objects, id, dag)?;
    if revision.project() != project {
        return Err(integrity("foreign model revision"));
    }
    Ok(revision)
}

pub(crate) fn verify_realizations(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<RealizationVerificationReport> {
    verify_inner(tx, project, limits, start).map(|(report, _)| report)
}

fn verify_inner(
    tx: &ReadTransaction,
    project: ProjectId,
    limits: MaintenanceLimits,
    start: Instant,
) -> Result<(RealizationVerificationReport, u64)> {
    limits.deadline(start)?;
    let profile = crate::schema::read_profile(tx)?;
    let dag = profile.has_dag();
    let bindings = tx.open_table(BRANCH_IDENTITIES)?;
    let descriptors = tx.open_table(EDIT_DESCRIPTORS)?;
    let resources = tx.open_table(EDIT_RESOURCES)?;
    let realizations = tx.open_table(EDIT_REALIZATIONS)?;
    let reverse = tx.open_table(REALIZATION_TX)?;
    let objects = tx.open_table(OBJECTS)?;
    let actions = tx.open_table(ACTIONS)?;
    let anchors = tx.open_table(ANCHORS)?;
    let refs = tx.open_table(REFS)?;
    let transactions = tx.open_table(TRANSACTIONS)?;
    let mut report = RealizationVerificationReport {
        branches: bindings.len()?,
        descriptors: descriptors.len()?,
        resources: resources.len()?,
        realizations: realizations.len()?,
        reverse_transactions: reverse.len()?,
        bytes: 0,
    };
    let object_count = report
        .descriptors
        .checked_add(report.resources)
        .and_then(|n| n.checked_add(report.realizations))
        .ok_or(Error::Limit("realization object count"))?;
    let tx_count = report
        .realizations
        .checked_add(report.reverse_transactions)
        .ok_or(Error::Limit("realization transaction count"))?;
    limits.counts(object_count, report.branches, tx_count)?;
    if report.branches != refs.len()? {
        return Err(integrity(
            "stable branch binding inventory differs from refs",
        ));
    }
    let file = tempfile::tempfile()?;
    let scratch = Database::builder()
        .set_cache_size(16 * 1024 * 1024)
        .create_file(file)?;
    let mut scratch_tx = scratch.begin_write()?;
    scratch_tx.set_durability(Durability::None)?;
    let mut metadata = scratch_tx.open_table(RESOURCE_META)?;
    let mut states = scratch_tx.open_table(RESOURCE_STATE)?;
    let mut intents = scratch_tx.open_table(INTENTS)?;
    let mut branch_ids = scratch_tx.open_table(BRANCH_IDS)?;
    for entry in bindings.iter()? {
        let (name, value) = entry?;
        account(
            &mut report,
            name.value().len(),
            value.value().len(),
            32,
            limits,
            start,
        )?;
        branch_name(name.value()).map_err(|_| integrity("invalid stable branch name"))?;
        if value.value().len() != 32 {
            return Err(integrity("invalid stable branch binding"));
        }
        let branch = &value.value()[..16];
        let domain = &value.value()[16..];
        if refs.get(name.value())?.is_none() || anchors.get(domain)?.is_none() {
            return Err(integrity(
                "stable branch has no ref or authority declaration",
            ));
        }
        if branch_ids.get(branch)?.is_some() {
            return Err(integrity("stable branch identity is aliased"));
        }
        branch_ids.insert(branch, name.value())?;
    }
    let mut resource_hashes = 0u64;
    for entry in resources.iter()? {
        let (key, value) = entry?;
        account(
            &mut report,
            key.value().len(),
            value.value().len(),
            limits.max_resource_bytes,
            limits,
            start,
        )?;
        let id = cid(key.value())?;
        // Hash each retained resource once, independent of descriptor/history
        // fanout. Subsequent passes use only the verified typed metadata.
        if ContentId::hash(value.value()) != id {
            return Err(integrity("retained resource hash mismatch"));
        }
        resource_hashes += 1;
        let resource = Resource::from_canonical_bytes(value.value())?;
        metadata.insert(
            id.as_bytes().as_slice(),
            encode_metadata(&resource).as_slice(),
        )?;
    }
    for entry in resources.iter()? {
        let (key, _) = entry?;
        verify_resource_graph(cid(key.value())?, &metadata, &mut states, limits, start)?;
    }
    for entry in descriptors.iter()? {
        let (key, value) = entry?;
        account(
            &mut report,
            key.value().len(),
            value.value().len(),
            limits.max_descriptor_bytes,
            limits,
            start,
        )?;
        let id = cid(key.value())?;
        let descriptor = EditDescriptor::decode(value.value())?;
        if descriptor.project != project || descriptor.content_id()? != id {
            return Err(integrity("descriptor project or identity mismatch"));
        }
        if let Some(parent) = descriptor.request.expected_head {
            model_revision(&objects, parent, project, dag)?;
        }
        for read in &descriptor.reads {
            if let Some(expected) = read.expected {
                blob(&objects, expected, false)?;
            }
        }
        let intent = descriptor.edit_intent(
            Limits::default(),
            |id| blob(&objects, id, true),
            |id, kind| {
                if states
                    .get(id.as_bytes().as_slice())?
                    .is_none_or(|v| v.value() != 2)
                {
                    return Err(Error::Missing(id));
                }
                let value = metadata
                    .get(id.as_bytes().as_slice())?
                    .ok_or(Error::Missing(id))?;
                let metadata = decode_metadata(value.value())?;
                if metadata.kind != kind {
                    return Err(integrity("descriptor resource kind mismatch"));
                }
                Ok(metadata)
            },
        )?;
        let bytes = serde_json::to_vec(&intent).map_err(|e| integrity(e.to_string()))?;
        intents.insert(id.as_bytes().as_slice(), bytes.as_slice())?;
    }
    // Shape-proof reads share one budget across the complete history pass,
    // independent of each realization's temporary overlay and scratch caps.
    let mut edit_budget = tree::EditBudget::new(limits.max_shape_reads);
    for entry in realizations.iter()? {
        let (key, value) = entry?;
        account(
            &mut report,
            key.value().len(),
            value.value().len(),
            limits
                .max_object_bytes
                .min(MAX_REALIZATION_JSON_BYTES as u64),
            limits,
            start,
        )?;
        if key.value().len() != 32 {
            return Err(integrity("invalid realization action key"));
        }
        let domain = DomainId::from_bytes(key.value()[..16].try_into().expect("length checked"));
        let action_id = ActionId::from_bytes(key.value()[16..].try_into().expect("length checked"));
        let realized = decode_realization(value.value())?;
        crate::ref_namespace::ensure_model_read(tx, profile, realized.transaction)
            .map_err(crate::ref_namespace::retained_error)?;
        let action_row = actions
            .get(key.value())?
            .ok_or_else(|| integrity("realization has no retained signed action"))?;
        let retained = decode_retained(action_row.value())?;
        let action = &retained.action;
        if action.body.project != project
            || action.body.domain != domain
            || action.body.id != action_id
            || action.content_id().map_err(|e| integrity(e.to_string()))? != realized.signed_content
        {
            return Err(integrity("realization signed action mismatch"));
        }
        let Operation::Edit(signed_intent) = &action.body.operation else {
            return Err(integrity("realization action is not an edit"));
        };
        let descriptor_row = descriptors
            .get(realized.descriptor_id.as_bytes().as_slice())?
            .ok_or(Error::Missing(realized.descriptor_id))?;
        let descriptor = EditDescriptor::decode(descriptor_row.value())?;
        let intent_row = intents
            .get(realized.descriptor_id.as_bytes().as_slice())?
            .ok_or_else(|| integrity("descriptor intent was not verified"))?;
        let intent: EditIntent =
            serde_json::from_slice(intent_row.value()).map_err(|e| integrity(e.to_string()))?;
        if &intent != signed_intent
            || intent.change_set != realized.request
            || descriptor.branch != realized.branch
            || descriptor.request.transaction != realized.transaction
        {
            return Err(integrity(
                "realization does not bind its exact descriptor intent",
            ));
        }
        let binding = bindings
            .get(descriptor.request.branch.as_str())?
            .ok_or_else(|| integrity("realization stable branch is unbound"))?;
        let mut expected_binding = realized.branch.as_bytes().to_vec();
        expected_binding.extend_from_slice(domain.as_bytes());
        if binding.value() != expected_binding {
            return Err(integrity("realization branch domain mismatch"));
        }
        let rev = revision(&objects, realized.revision, project)?;
        if rev.request != realized.request
            || rev.transaction != realized.transaction
            || rev.parent != descriptor.request.expected_head
            || rev.message != descriptor.request.message
        {
            return Err(integrity("realization revision context mismatch"));
        }
        let receipt = transactions
            .get(realized.transaction.as_bytes().as_slice())?
            .ok_or_else(|| integrity("realization has no native transaction receipt"))?;
        let mut expected_receipt = realized.request.as_bytes().to_vec();
        expected_receipt.extend_from_slice(realized.revision.as_bytes());
        if receipt.value() != expected_receipt {
            return Err(integrity("realization native transaction receipt mismatch"));
        }
        if reverse
            .get(realized.transaction.as_bytes().as_slice())?
            .is_none_or(|row| row.value() != key.value())
        {
            return Err(integrity("realization reverse transaction index mismatch"));
        }
        let parent = rev
            .parent
            .map(|id| model_revision(&objects, id, project, dag))
            .transpose()?
            .and_then(|revision| revision.root());
        let mut overlay = Overlay {
            source: &objects,
            generated: BTreeMap::new(),
            bytes: 0,
            limits,
            start,
        };
        for read in &descriptor.reads {
            if tree::get(&mut overlay, parent, read.element)? != read.expected {
                return Err(integrity("realization read precondition mismatch"));
            }
        }
        let result = if parent.is_none() {
            if descriptor.request.changes.len() > limits.max_pending_work {
                return Err(Error::Limit("realization initial build pending work"));
            }
            let entries = descriptor
                .request
                .changes
                .iter()
                .filter_map(|change| change.replacement_blob.map(|value| (change.element, value)))
                .collect::<Vec<_>>();
            tree::build(&mut overlay, &entries)?
        } else {
            let mut result = parent;
            for change in &descriptor.request.changes {
                result = tree::set_with_budget(
                    &mut overlay,
                    result,
                    change.element,
                    change.replacement_blob,
                    &mut edit_budget,
                )?;
            }
            result
        };
        if result != rev.root {
            return Err(integrity(
                "realization result differs from exact signed changes",
            ));
        }
    }
    for entry in reverse.iter()? {
        let (key, value) = entry?;
        account(
            &mut report,
            key.value().len(),
            value.value().len(),
            32,
            limits,
            start,
        )?;
        if key.value().len() != 16 || value.value().len() != 32 {
            return Err(integrity("invalid realization reverse transaction row"));
        }
        let transaction =
            crate::TransactionId::from_bytes(key.value().try_into().expect("length checked"));
        crate::ref_namespace::ensure_model_read(tx, profile, transaction)
            .map_err(crate::ref_namespace::retained_error)?;
        let row = realizations
            .get(value.value())?
            .ok_or_else(|| integrity("orphan realization reverse transaction"))?;
        if decode_realization(row.value())?
            .transaction
            .as_bytes()
            .as_slice()
            != key.value()
        {
            return Err(integrity(
                "reverse transaction points to a different realization",
            ));
        }
    }
    limits.deadline(start)?;
    Ok((report, resource_hashes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BranchBinding, BranchId, Change, CommitRequest, ElementId, NodeId, RealizationContext,
        Repository, SessionId, SignedEditRequest, TransactionId, UserId,
        authority_store::RetainedAction,
        edit::{EditPackage, ReadExpectation},
        identity::{
            action::{ActionBody, SigningIntent, sign_action},
            crypto::{MemorySigner, Signer},
            policy::{
                ControlChange, Permission, PolicyState, SignedControlRecord, Subject, TrustAnchor,
            },
        },
    };
    use std::time::Duration;

    struct Fixture {
        repo: Repository,
        _directory: tempfile::TempDir,
        anchor: TrustAnchor,
        policy: PolicyState,
        root: MemorySigner,
        user: MemorySigner,
        branch: BranchId,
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
            let anchor = TrustAnchor::new(
                repo.project(),
                DomainId::from_bytes([3; 16]),
                root.public_key(),
            );
            repo.register_authority(anchor.clone()).unwrap();
            let branch = BranchId::from_bytes([4; 16]);
            repo.enable_signed_realization(&[BranchBinding {
                name: "main".into(),
                branch,
                domain: anchor.domain(),
            }])
            .unwrap();
            let policy = PolicyState::new(anchor.clone());
            let user = MemorySigner::from_seed([5; 32]);
            let mut fixture = Self {
                repo,
                _directory: directory,
                anchor,
                policy,
                root,
                user,
                branch,
            };
            fixture.control(ControlChange::Enroll {
                subject: fixture.actor(),
                public_key: fixture.user.public_key(),
                permissions: vec![Permission::Edit],
            });
            fixture
        }
        fn actor(&self) -> Subject {
            Subject::User(UserId::from_bytes([6; 16]))
        }
        fn control(&mut self, change: ControlChange) {
            let record = self
                .policy
                .prepare_control(change, self.root.public_key().credential_id());
            let confirmation = record.digest().unwrap();
            let signed =
                SignedControlRecord::sign_record(record, &mut self.root, confirmation).unwrap();
            self.repo
                .append_control(&self.anchor, self.policy.head(), signed.clone())
                .unwrap();
            self.policy.apply(signed).unwrap();
        }
        fn request(&mut self, id: u128, resources: Vec<Resource>) -> SignedEditRequest {
            let head = self.repo.head("main").unwrap();
            let element = ElementId::from_bytes([7; 16]);
            let expected = head
                .and_then(|revision| self.repo.value(revision, element).unwrap())
                .map(|bytes| Repository::blob_id(&bytes));
            let package = EditPackage {
                project: self.repo.project(),
                branch: self.branch,
                request: CommitRequest {
                    branch: "main".into(),
                    transaction: TransactionId::from_bytes(id.to_be_bytes()),
                    expected_head: head,
                    changes: vec![Change {
                        element,
                        expected,
                        value: Some(id.to_be_bytes().to_vec()),
                    }],
                    message: format!("Signed change {id}"),
                },
                reads: vec![ReadExpectation { element, expected }],
                resources,
            };
            let body = ActionBody {
                version: 1,
                profile: 1,
                project: self.repo.project(),
                domain: self.anchor.domain(),
                id: ActionId::from_bytes(id.to_be_bytes()),
                actor: self.actor(),
                credential: self.user.public_key().credential_id(),
                node: NodeId::from_bytes([8; 16]),
                session: SessionId::from_bytes([9; 16]),
                policy: self.policy.head(),
                claimed_timestamp: None,
                sources: vec![],
                operation: Operation::Edit(package.edit_intent(Limits::default()).unwrap()),
            };
            let action = sign_action(body, &mut self.user, SigningIntent::Routine).unwrap();
            SignedEditRequest { action, package }
        }
        fn apply(&self, request: &SignedEditRequest) -> crate::RealizationReceipt {
            self.repo
                .realize_edit(
                    RealizationContext {
                        anchor: &self.anchor,
                        remembered_policy: Some(self.policy.head()),
                        expected_policy: self.policy.head(),
                    },
                    request,
                )
                .unwrap()
        }
        fn raw(&self, table: TableDefinition<&[u8], &[u8]>, key: &[u8], value: &[u8]) {
            let tx = self.repo.db.begin_write().unwrap();
            tx.open_table(table).unwrap().insert(key, value).unwrap();
            tx.commit().unwrap();
        }
        fn action_key(&self, id: ActionId) -> Vec<u8> {
            let mut key = self.anchor.domain().as_bytes().to_vec();
            key.extend_from_slice(id.as_bytes());
            key
        }
        fn inspect(&self) -> Result<(RealizationVerificationReport, u64)> {
            verify_inner(
                &self.repo.db.begin_read()?,
                self.repo.project(),
                MaintenanceLimits::default(),
                Instant::now(),
            )
        }
        fn error(&self) -> String {
            self.inspect().err().unwrap().to_string()
        }
    }
    fn promotion_keys() -> [ElementId; 5] {
        // A bounded increasing key/priority subsequence produces a canonical
        // right-only treap. Omitting its first two keys makes successive root
        // promotions scan exactly three and four inherited nodes.
        let mut tails: Vec<Vec<ElementId>> = Vec::new();
        for number in 0..10_000u128 {
            let key = ElementId::from_bytes(number.to_be_bytes());
            let position = tails.partition_point(|path| tree::above(*path.last().unwrap(), key));
            let mut path = position
                .checked_sub(1)
                .map(|index| tails[index].clone())
                .unwrap_or_default();
            path.push(key);
            if path.len() == 5 {
                return path.try_into().expect("fixed bounded sequence length");
            }
            if position == tails.len() {
                tails.push(path);
            } else {
                tails[position] = path;
            }
        }
        panic!("bounded priority fixture did not produce five nodes");
    }
    fn shape_baseline(fixture: &Fixture, keys: &[ElementId]) {
        fixture
            .repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([90; 16]),
                expected_head: None,
                changes: keys
                    .iter()
                    .map(|element| Change {
                        element: *element,
                        expected: None,
                        value: Some(b"baseline".to_vec()),
                    })
                    .collect(),
                message: "Unsigned shape-proof baseline".into(),
            })
            .unwrap();
    }
    fn signed_shape_change(
        fixture: &mut Fixture,
        id: u128,
        element: ElementId,
    ) -> SignedEditRequest {
        let mut request = fixture.request(id, vec![]);
        let expected = request
            .package
            .request
            .expected_head
            .and_then(|head| fixture.repo.value(head, element).unwrap())
            .map(|value| Repository::blob_id(&value));
        request.package.request.changes = vec![Change {
            element,
            expected,
            value: Some(id.to_be_bytes().to_vec()),
        }];
        request.package.reads = vec![ReadExpectation { element, expected }];
        request.action.body.operation =
            Operation::Edit(request.package.edit_intent(Limits::default()).unwrap());
        request.action = sign_action(
            request.action.body,
            &mut fixture.user,
            SigningIntent::Routine,
        )
        .unwrap();
        request
    }
    fn shape_limits(max_shape_reads: usize) -> MaintenanceLimits {
        MaintenanceLimits {
            max_shape_reads,
            ..MaintenanceLimits::default()
        }
    }
    fn resource(bytes: &[u8]) -> Resource {
        Resource {
            kind: ResourceKind::Blob,
            bytes: bytes.to_vec(),
            dependencies: vec![],
        }
    }

    #[test]
    fn maintenance_shape_quota_is_exact_and_failure_preserves_native_evidence() {
        let mut fixture = Fixture::new();
        let keys = promotion_keys();
        shape_baseline(&fixture, &keys[2..]);
        let request = signed_shape_change(&mut fixture, 1, keys[1]);
        let applied = fixture.apply(&request);
        let head = fixture.repo.head("main").unwrap();
        let witness = fixture
            ._directory
            .path()
            .join("repo/.bimv-storage/witness.json");
        let witness_before = std::fs::read(&witness).unwrap();
        assert_eq!(
            fixture
                .repo
                .verify(shape_limits(3))
                .unwrap()
                .edit_realizations,
            1
        );
        assert!(matches!(
            fixture.repo.verify(shape_limits(2)),
            Err(Error::Limit("tree reshape verification reads"))
        ));
        assert_eq!(fixture.repo.head("main").unwrap(), head);
        assert_eq!(std::fs::read(&witness).unwrap(), witness_before);
        let retained = fixture
            .repo
            .realization(fixture.anchor.domain(), request.action.body.id)
            .unwrap();
        assert_eq!(retained.revision, applied.revision);
        let retried = fixture.apply(&request);
        assert!(retried.replayed);
        assert_eq!(retried.revision, applied.revision);
        assert_eq!(std::fs::read(&witness).unwrap(), witness_before);

        // Snapshot transfer must carry the explicit history budget through its
        // actual verification paths, not quietly restore the writer default.
        let backup = fixture._directory.path().join("shape-exact.backup");
        let exported = fixture
            .repo
            .export_backup(&backup, shape_limits(3))
            .unwrap();
        let rejected_backup = fixture._directory.path().join("shape-too-small.backup");
        assert!(matches!(
            fixture
                .repo
                .export_backup(&rejected_backup, shape_limits(2)),
            Err(Error::Limit("tree reshape verification reads"))
        ));
        assert!(!rejected_backup.exists());
        let rejected_destination = fixture._directory.path().join("rejected-restore");
        assert!(matches!(
            Repository::restore_backup(
                &backup,
                &rejected_destination,
                Some(exported.snapshot),
                shape_limits(2),
            ),
            Err(Error::Limit("tree reshape verification reads"))
        ));
        assert!(!rejected_destination.exists());
        let (restored, restored_report) = Repository::restore_backup(
            &backup,
            fixture._directory.path().join("restored-exact"),
            Some(exported.snapshot),
            shape_limits(3),
        )
        .unwrap();
        assert_eq!(restored_report.snapshot, exported.snapshot);
        assert_eq!(
            restored.verify(shape_limits(3)).unwrap().edit_realizations,
            1
        );
        assert_eq!(restored.head("main").unwrap(), head);
        let reexport = fixture._directory.path().join("restored-reexport.backup");
        let reexported = restored.export_backup(&reexport, shape_limits(3)).unwrap();
        assert_eq!(reexported.snapshot, exported.snapshot);
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            std::fs::read(reexport).unwrap()
        );
        assert_eq!(fixture.repo.head("main").unwrap(), head);
        assert_eq!(std::fs::read(witness).unwrap(), witness_before);
    }

    #[test]
    fn maintenance_shape_quota_is_shared_across_all_signed_realizations() {
        let mut fixture = Fixture::new();
        let keys = promotion_keys();
        shape_baseline(&fixture, &keys[2..]);
        let first = signed_shape_change(&mut fixture, 1, keys[1]);
        fixture.apply(&first);
        let second = signed_shape_change(&mut fixture, 2, keys[0]);
        fixture.apply(&second);
        // Each request independently needs only three or four shape reads;
        // the complete retained-history pass needs their combined allowance.
        for cap in [4, 6] {
            assert!(matches!(
                fixture.repo.verify(shape_limits(cap)),
                Err(Error::Limit("tree reshape verification reads"))
            ));
        }
        assert_eq!(
            fixture
                .repo
                .verify(shape_limits(7))
                .unwrap()
                .edit_realizations,
            2
        );
    }

    #[test]
    fn value_only_signed_history_accepts_zero_maintenance_shape_reads() {
        let mut fixture = Fixture::new();
        shape_baseline(&fixture, &[ElementId::from_bytes([7; 16])]);
        for id in 1..=2 {
            let request = fixture.request(id, vec![]);
            fixture.apply(&request);
        }
        assert_eq!(
            fixture
                .repo
                .verify(shape_limits(0))
                .unwrap()
                .edit_realizations,
            2
        );
        assert_eq!(
            MaintenanceLimits::default().max_shape_reads,
            tree::DEFAULT_MAX_SHAPE_READS
        );
    }

    #[test]
    fn complete_realization_and_later_revocation_keep_original_eligibility() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![resource(b"asset")]);
        let first = f.apply(&request);
        let (report, hashes) = f.inspect().unwrap();
        assert_eq!(
            (
                report.branches,
                report.descriptors,
                report.resources,
                report.realizations,
                report.reverse_transactions,
                hashes
            ),
            (1, 1, 1, 1, 1, 1)
        );
        f.control(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        let retry = f.apply(&request);
        assert!(retry.replayed);
        assert_eq!(retry.realized_policy, first.realized_policy);
        let verified = f.repo.verify(MaintenanceLimits::default()).unwrap();
        assert_eq!(verified.retained_actions, 1);
    }

    #[test]
    fn resource_payloads_are_hashed_once_across_retained_descriptors() {
        let mut f = Fixture::new();
        let blob = resource(&vec![0x5a; 1 << 20]);
        let manifest = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: blob.content_id().unwrap(),
                kind: ResourceKind::Blob,
            }],
        };
        let mut shared = vec![blob, manifest];
        shared.sort_by_key(|resource| resource.content_id().unwrap());
        for id in 1..=100 {
            let request = f.request(id, shared.clone());
            f.apply(&request);
        }
        let (report, hashes) = f.inspect().unwrap();
        assert_eq!(
            (
                report.descriptors,
                report.realizations,
                report.resources,
                hashes
            ),
            (100, 100, 2, 2)
        );
        let tx = f.repo.db.begin_read().unwrap();
        assert_eq!(
            crate::authority_verification::verification_work_counts(
                &tx,
                f.repo.project(),
                MaintenanceLimits::default(),
                Instant::now()
            )
            .unwrap(),
            (1, 100, 100, 100)
        );
    }

    #[test]
    fn empty_parent_bulk_transition_matches_the_native_linear_builder() {
        let mut f = Fixture::new();
        let mut request = f.request(1, vec![]);
        request.package.request.changes = (0..1000u128)
            .map(|index| Change {
                element: ElementId::from_bytes(index.to_be_bytes()),
                expected: None,
                value: Some(index.to_be_bytes().to_vec()),
            })
            .collect();
        request.package.reads = request
            .package
            .request
            .changes
            .iter()
            .map(|change| ReadExpectation {
                element: change.element,
                expected: None,
            })
            .collect();
        request.action.body.operation =
            Operation::Edit(request.package.edit_intent(Limits::default()).unwrap());
        request.action =
            sign_action(request.action.body, &mut f.user, SigningIntent::Routine).unwrap();
        f.apply(&request);
        assert_eq!(f.inspect().unwrap().0.realizations, 1);
    }

    #[test]
    fn descriptor_closure_is_exact_even_when_omitted_leaves_exist_globally() {
        let mut f = Fixture::new();
        let leaf = resource(b"shared leaf");
        let manifest = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: leaf.content_id().unwrap(),
                kind: ResourceKind::Blob,
            }],
        };
        let manifest_id = manifest.content_id().unwrap();
        let mut resources = vec![leaf, manifest];
        resources.sort_by_key(|resource| resource.content_id().unwrap());
        let request = f.request(1, resources);
        let receipt = f.apply(&request);
        let mut descriptor = f.repo.edit_descriptor(receipt.descriptor_id).unwrap();
        descriptor
            .resources
            .retain(|reference| reference.id == manifest_id);
        descriptor.request.transaction = TransactionId::from_bytes([77; 16]);
        let id = descriptor.content_id().unwrap();
        f.raw(
            EDIT_DESCRIPTORS,
            id.as_bytes(),
            &descriptor.canonical_bytes().unwrap(),
        );
        assert!(f.inspect().is_err());
    }

    #[test]
    fn unreferenced_resource_graphs_still_require_typed_complete_dependencies() {
        let f = Fixture::new();
        let leaf = resource(b"leaf");
        let leaf_id = leaf.content_id().unwrap();
        f.raw(
            EDIT_RESOURCES,
            leaf_id.as_bytes(),
            &leaf.canonical_bytes().unwrap(),
        );
        let malformed = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: leaf_id,
                kind: ResourceKind::Manifest,
            }],
        };
        f.raw(
            EDIT_RESOURCES,
            malformed.content_id().unwrap().as_bytes(),
            &malformed.canonical_bytes().unwrap(),
        );
        assert!(f.error().contains("dependency kind mismatch"));
        let f = Fixture::new();
        let missing = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: ContentId::hash(b"missing leaf"),
                kind: ResourceKind::Blob,
            }],
        };
        f.raw(
            EDIT_RESOURCES,
            missing.content_id().unwrap().as_bytes(),
            &missing.canonical_bytes().unwrap(),
        );
        assert!(matches!(f.inspect(), Err(Error::Missing(_))));
    }

    #[test]
    fn tampered_resource_payload_and_malformed_or_missing_leaf_fail() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![resource(b"original")]);
        f.apply(&request);
        let id = request.package.resources[0].content_id().unwrap();
        f.raw(
            EDIT_RESOURCES,
            id.as_bytes(),
            &resource(b"modified").canonical_bytes().unwrap(),
        );
        assert!(f.error().contains("resource hash mismatch"));
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(EDIT_RESOURCES)
            .unwrap()
            .remove(id.as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(f.inspect().is_err());
    }

    #[test]
    fn record_descriptor_and_reverse_links_cannot_be_substituted() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![]);
        let receipt = f.apply(&request);
        let key = f.action_key(request.action.body.id);
        let mut record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        record.descriptor_id = ContentId::hash(b"missing descriptor");
        f.raw(
            EDIT_REALIZATIONS,
            &key,
            &serde_json::to_vec(&record).unwrap(),
        );
        assert!(f.inspect().is_err());
        record.descriptor_id = receipt.descriptor_id;
        f.raw(
            EDIT_REALIZATIONS,
            &key,
            &serde_json::to_vec(&record).unwrap(),
        );
        f.raw(REALIZATION_TX, record.transaction.as_bytes(), &[0; 32]);
        assert!(f.error().contains("reverse transaction"));
    }

    #[test]
    fn later_policy_cannot_be_forged_as_first_application_after_revocation() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![]);
        f.apply(&request);
        f.control(ControlChange::Revoke {
            credential: f.user.public_key().credential_id(),
        });
        let mut record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        record.realized_policy = f.policy.head();
        f.raw(
            EDIT_REALIZATIONS,
            &f.action_key(request.action.body.id),
            &serde_json::to_vec(&record).unwrap(),
        );
        assert!(f.inspect().is_ok());
        let tx = f.repo.db.begin_read().unwrap();
        let error = crate::authority_verification::verify_authority_journal(
            &tx,
            f.repo.project(),
            MaintenanceLimits::default(),
            Instant::now(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not authorized"));
    }

    #[test]
    fn exact_model_replay_detects_unrelated_result_changes_with_matching_receipts() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![]);
        let receipt = f.apply(&request);
        let extra = f
            .repo
            .commit(&CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([88; 16]),
                expected_head: Some(receipt.revision),
                changes: vec![Change {
                    element: ElementId::from_bytes([99; 16]),
                    expected: None,
                    value: Some(b"unrelated".to_vec()),
                }],
                message: "Extra unsigned draft".into(),
            })
            .unwrap();
        let extra_revision = f.repo.revision(extra.revision).unwrap();
        let original = f.repo.revision(receipt.revision).unwrap();
        let mut forged = original;
        forged.root = extra_revision.root;
        let bytes = forged.encode();
        let id = ContentId::hash(&bytes);
        f.raw(OBJECTS, id.as_bytes(), &bytes);
        let mut record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        record.revision = id;
        f.raw(
            EDIT_REALIZATIONS,
            &f.action_key(request.action.body.id),
            &serde_json::to_vec(&record).unwrap(),
        );
        let mut transaction = record.request.as_bytes().to_vec();
        transaction.extend_from_slice(id.as_bytes());
        f.raw(TRANSACTIONS, record.transaction.as_bytes(), &transaction);
        // Coherently replace the original immutable revision and receipt and
        // remove the temporary draft revision. All native hashes, closures,
        // transaction indexes and realization links agree with the forgery.
        let tx = f.repo.db.begin_write().unwrap();
        {
            let mut objects = tx.open_table(OBJECTS).unwrap();
            objects
                .remove(receipt.revision.as_bytes().as_slice())
                .unwrap();
            objects
                .remove(extra.revision.as_bytes().as_slice())
                .unwrap();
        }
        tx.open_table(TRANSACTIONS)
            .unwrap()
            .remove(TransactionId::from_bytes([88; 16]).as_bytes().as_slice())
            .unwrap();
        tx.open_table(REFS)
            .unwrap()
            .insert("main", id.as_bytes().as_slice())
            .unwrap();
        tx.commit().unwrap();
        assert!(
            f.error()
                .contains("result differs from exact signed changes")
        );
        assert!(
            f.repo
                .verify(MaintenanceLimits::default())
                .unwrap_err()
                .to_string()
                .contains("result differs from exact signed changes")
        );
    }

    #[test]
    fn valid_signature_and_revision_do_not_bypass_read_only_preconditions() {
        let mut f = Fixture::new();
        let first = f.request(1, vec![]);
        let original = f.apply(&first);
        let mut request = f.request(2, vec![]);
        request.package.reads.push(ReadExpectation {
            element: ElementId::from_bytes([10; 16]),
            expected: None,
        });
        request.action.body.operation =
            Operation::Edit(request.package.edit_intent(Limits::default()).unwrap());
        request.action =
            sign_action(request.action.body, &mut f.user, SigningIntent::Routine).unwrap();
        let receipt = f.apply(&request);
        let mut descriptor = f.repo.edit_descriptor(receipt.descriptor_id).unwrap();
        // A real existing blob, but absent at this read-only element in parent.
        descriptor.reads[1].expected = Some(Repository::blob_id(&1u128.to_be_bytes()));
        let intent = descriptor
            .edit_intent(
                Limits::default(),
                |id| {
                    let tx = f.repo.db.begin_read().unwrap();
                    let objects = tx.open_table(OBJECTS).unwrap();
                    blob(&objects, id, true)
                },
                |_, _| unreachable!(),
            )
            .unwrap();
        let descriptor_id = descriptor.content_id().unwrap();
        f.raw(
            EDIT_DESCRIPTORS,
            descriptor_id.as_bytes(),
            &descriptor.canonical_bytes().unwrap(),
        );
        request.action.body.operation = Operation::Edit(intent);
        request.action =
            sign_action(request.action.body, &mut f.user, SigningIntent::Routine).unwrap();
        let key = f.action_key(request.action.body.id);
        f.raw(
            ACTIONS,
            &key,
            &serde_json::to_vec(&RetainedAction {
                action: request.action.clone(),
                retained_policy: f.policy.head(),
            })
            .unwrap(),
        );
        let mut record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        record.descriptor_id = descriptor_id;
        record.signed_content = request.action.content_id().unwrap();
        f.raw(
            EDIT_REALIZATIONS,
            &key,
            &serde_json::to_vec(&record).unwrap(),
        );
        assert!(f.error().contains("read precondition mismatch"));
        assert_eq!(
            f.repo.revision(receipt.revision).unwrap().parent,
            Some(original.revision)
        );
    }

    #[test]
    fn sparse_replay_scratch_is_independent_of_exact_authoritative_byte_budget() {
        let mut f = Fixture::new();
        let baseline = CommitRequest {
            branch: "main".into(),
            transaction: TransactionId::from_bytes([90; 16]),
            expected_head: None,
            message: "Baseline for sparse signed replay".into(),
            changes: (0..1000u128)
                .map(|index| Change {
                    element: ElementId::from_bytes(index.to_be_bytes()),
                    expected: None,
                    value: Some(index.to_be_bytes().to_vec()),
                })
                .collect(),
        };
        f.repo.commit(&baseline).unwrap();
        let mut request = f.request(1, vec![]);
        request.package.request.changes = (0..1000u128)
            .step_by(10)
            .map(|index| Change {
                element: ElementId::from_bytes(index.to_be_bytes()),
                expected: Some(Repository::blob_id(&index.to_be_bytes())),
                value: Some((index + 2000).to_be_bytes().to_vec()),
            })
            .collect();
        request.package.reads = request
            .package
            .request
            .changes
            .iter()
            .map(|change| ReadExpectation {
                element: change.element,
                expected: change.expected,
            })
            .collect();
        request.action.body.operation =
            Operation::Edit(request.package.edit_intent(Limits::default()).unwrap());
        request.action =
            sign_action(request.action.body, &mut f.user, SigningIntent::Routine).unwrap();
        f.apply(&request);
        let report = f.repo.verify(MaintenanceLimits::default()).unwrap();
        let exact_bytes = report.object_bytes + report.authority_bytes + report.realization_bytes;
        let checked = f.repo.verify(MaintenanceLimits {
            max_bytes: exact_bytes,
            ..MaintenanceLimits::default()
        });
        assert!(
            checked.is_ok(),
            "valid retained bytes fit the authoritative budget: {checked:?}"
        );
    }

    #[test]
    fn per_kind_aggregate_deadline_and_overlay_limits_are_enforced() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![resource(b"asset")]);
        f.apply(&request);
        for limits in [
            MaintenanceLimits {
                max_resource_bytes: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_descriptor_bytes: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_transactions: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_objects: 2,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_branches: 0,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_bytes: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_pending_work: 0,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_scratch_bytes: 1,
                ..MaintenanceLimits::default()
            },
            MaintenanceLimits {
                max_duration: Duration::ZERO,
                ..MaintenanceLimits::default()
            },
        ] {
            assert!(matches!(
                verify_realizations(
                    &f.repo.db.begin_read().unwrap(),
                    f.repo.project(),
                    limits,
                    Instant::now()
                ),
                Err(Error::Limit(_))
            ));
        }
    }

    #[test]
    fn noncanonical_realization_and_unbound_or_aliased_branches_fail() {
        let mut f = Fixture::new();
        let request = f.request(1, vec![]);
        f.apply(&request);
        let key = f.action_key(request.action.body.id);
        let record = f
            .repo
            .realization(f.anchor.domain(), request.action.body.id)
            .unwrap();
        let mut bytes = vec![b' '];
        bytes.extend_from_slice(&serde_json::to_vec(&record).unwrap());
        f.raw(EDIT_REALIZATIONS, &key, &bytes);
        assert!(f.error().contains("noncanonical"));
        f.raw(
            EDIT_REALIZATIONS,
            &key,
            &serde_json::to_vec(&record).unwrap(),
        );
        let tx = f.repo.db.begin_write().unwrap();
        tx.open_table(BRANCH_IDENTITIES)
            .unwrap()
            .remove("main")
            .unwrap();
        tx.commit().unwrap();
        assert!(f.error().contains("binding inventory"));
    }
}
