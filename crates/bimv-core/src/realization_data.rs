// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable normalized realization descriptors. A descriptor identifies exact
//! preimages and verified immutable leaves, not a consensus admission receipt.
use crate::draft::{blob_id, branch_name, request_bytes};
use crate::edit::{
    EditPackage, MAX_READ_EXPECTATIONS, MAX_RESOURCE_BYTES, MAX_RESOURCE_EDGES, MAX_RESOURCES,
    ReadExpectation, Resource, ResourceDependency, ResourceKind, bounded_sequence,
    check_dependency_graph, empty_base, read_expectations_bytes, resource_reference_bytes,
    validate_resource_shape,
};
use crate::identity::action::{EditIntent, SignedAction};
use crate::{
    BranchId, Change, CommitRequest, ContentId, DomainId, ElementId, Error, Limits, ProjectId,
    Result, TransactionId,
};
use serde::{Deserialize, Serialize};
use std::io::Write;

pub const DESCRIPTOR_PROFILE: u16 = 1;
pub const MAX_DESCRIPTOR_BYTES: usize = 32 << 20;
const DESCRIPTOR_DOMAIN: &[u8] = b"bimv/edit-descriptor/opaque-v1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchBinding {
    pub name: String,
    pub branch: BranchId,
    pub domain: DomainId,
}
impl BranchBinding {
    pub fn validate(&self) -> Result<()> {
        branch_name(&self.name)
    }
}

/// Transport input only. Hosts must bound bytes before deserialization.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEditRequest {
    pub action: SignedAction,
    pub package: EditPackage,
}

/// Payload-free summary of a leaf already checked against its content identity.
/// Descriptors still check exact declared-set closure and aggregate budgets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceMetadata {
    pub kind: ResourceKind,
    pub payload_bytes: u64,
    #[serde(deserialize_with = "deserialize_resources")]
    pub dependencies: Vec<ResourceDependency>,
}
impl From<&Resource> for ResourceMetadata {
    fn from(resource: &Resource) -> Self {
        Self {
            kind: resource.kind,
            payload_bytes: resource.bytes.len() as u64,
            dependencies: resource.dependencies.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescriptorChange {
    pub element: ElementId,
    pub expected: Option<ContentId>,
    pub replacement_blob: Option<ContentId>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DescriptorRequest {
    pub branch: String,
    pub transaction: TransactionId,
    pub expected_head: Option<ContentId>,
    pub message: String,
    #[serde(deserialize_with = "deserialize_changes")]
    pub changes: Vec<DescriptorChange>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditDescriptor {
    #[serde(deserialize_with = "deserialize_profile")]
    pub profile: u16,
    pub project: ProjectId,
    pub branch: BranchId,
    pub request: DescriptorRequest,
    #[serde(deserialize_with = "deserialize_reads")]
    pub reads: Vec<ReadExpectation>,
    #[serde(deserialize_with = "deserialize_resources")]
    pub resources: Vec<ResourceDependency>,
}
impl EditDescriptor {
    pub fn from_package(package: &EditPackage, limits: Limits) -> Result<Self> {
        package.validate(limits)?;
        let descriptor = Self {
            profile: DESCRIPTOR_PROFILE,
            project: package.project,
            branch: package.branch,
            request: DescriptorRequest {
                branch: package.request.branch.clone(),
                transaction: package.request.transaction,
                expected_head: package.request.expected_head,
                message: package.request.message.clone(),
                changes: package
                    .request
                    .changes
                    .iter()
                    .map(|change| DescriptorChange {
                        element: change.element,
                        expected: change.expected,
                        replacement_blob: change.value.as_ref().map(|value| blob_id(value)),
                    })
                    .collect(),
            },
            reads: package.reads.clone(),
            resources: package
                .resources
                .iter()
                .map(|resource| {
                    Ok(ResourceDependency {
                        kind: resource.kind,
                        id: resource.content_id()?,
                    })
                })
                .collect::<Result<_>>()?,
        };
        descriptor.canonical_bytes()?;
        Ok(descriptor)
    }
    pub fn validate(&self, limits: Limits) -> Result<()> {
        if self.profile != DESCRIPTOR_PROFILE {
            return Err(Error::Invalid("unsupported edit descriptor profile".into()));
        }
        branch_name(&self.request.branch)?;
        if self.request.message.len() > 4096
            || self.request.message.len() > limits.max_message_bytes
        {
            return Err(Error::Limit("descriptor message bytes"));
        }
        if self.request.changes.is_empty() {
            return Err(Error::Invalid("empty descriptor changeset".into()));
        }
        if self.request.changes.len() > limits.max_changes
            || self.request.changes.len() > MAX_READ_EXPECTATIONS
        {
            return Err(Error::Limit("descriptor changes"));
        }
        if self.reads.len() > MAX_READ_EXPECTATIONS {
            return Err(Error::Limit("descriptor reads"));
        }
        if self.resources.len() > MAX_RESOURCES {
            return Err(Error::Limit("descriptor resources"));
        }
        if self
            .request
            .changes
            .windows(2)
            .any(|pair| pair[0].element >= pair[1].element)
            || self
                .reads
                .windows(2)
                .any(|pair| pair[0].element >= pair[1].element)
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].id >= pair[1].id)
        {
            return Err(Error::Invalid(
                "descriptor identities must be unique and ascending".into(),
            ));
        }
        let mut index = 0;
        for change in &self.request.changes {
            while index < self.reads.len() && self.reads[index].element < change.element {
                index += 1;
            }
            if !self.reads.get(index).is_some_and(|read| {
                read.element == change.element && read.expected == change.expected
            }) {
                return Err(Error::Invalid(
                    "descriptor write and read expectations disagree".into(),
                ));
            }
        }
        Ok(())
    }
    /// Stored JSON has a single normalized field order, no whitespace or extra
    /// fields. The descriptor ID additionally includes a distinct hash domain.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate(profile_limits())?;
        let mut writer = BoundedWriter {
            bytes: Vec::new(),
            overflow: false,
        };
        if let Err(error) = serde_json::to_writer(&mut writer, self) {
            return Err(if writer.overflow {
                Error::Limit("canonical descriptor bytes")
            } else {
                Error::Invalid(error.to_string())
            });
        }
        Ok(writer.bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_DESCRIPTOR_BYTES {
            return Err(Error::Limit("canonical descriptor bytes"));
        }
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|error| Error::Integrity(format!("invalid edit descriptor: {error}")))?;
        if value.canonical_bytes()? != bytes {
            return Err(Error::Integrity("noncanonical edit descriptor JSON".into()));
        }
        Ok(value)
    }
    pub fn content_id(&self) -> Result<ContentId> {
        let mut bytes = DESCRIPTOR_DOMAIN.to_vec();
        bytes.extend_from_slice(&self.canonical_bytes()?);
        Ok(ContentId::hash(&bytes))
    }
    /// Fetches raw opaque element values, checking the native blob identity.
    pub fn reconstruct_request(
        &self,
        limits: Limits,
        mut lookup: impl FnMut(ContentId) -> Result<Vec<u8>>,
    ) -> Result<CommitRequest> {
        self.validate(limits)?;
        let mut total = 0usize;
        let mut changes = Vec::with_capacity(self.request.changes.len());
        for change in &self.request.changes {
            let value = match change.replacement_blob {
                None => None,
                Some(id) => {
                    let bytes = lookup(id)?;
                    if bytes.len() > limits.max_value_bytes {
                        return Err(Error::Limit("element value bytes"));
                    }
                    total = total
                        .checked_add(bytes.len())
                        .ok_or(Error::Limit("changeset bytes"))?;
                    if total > limits.max_commit_bytes {
                        return Err(Error::Limit("changeset bytes"));
                    }
                    if blob_id(&bytes) != id {
                        return Err(Error::Integrity(
                            "replacement blob identity mismatch".into(),
                        ));
                    }
                    Some(bytes)
                }
            };
            changes.push(Change {
                element: change.element,
                expected: change.expected,
                value,
            });
        }
        Ok(CommitRequest {
            branch: self.request.branch.clone(),
            transaction: self.request.transaction,
            expected_head: self.request.expected_head,
            changes,
            message: self.request.message.clone(),
        })
    }
    pub fn reconstruct(
        &self,
        limits: Limits,
        blob_lookup: impl FnMut(ContentId) -> Result<Vec<u8>>,
        mut resource_lookup: impl FnMut(ContentId) -> Result<Resource>,
    ) -> Result<EditPackage> {
        let request = self.reconstruct_request(limits, blob_lookup)?;
        let mut resources = Vec::with_capacity(self.resources.len());
        for reference in &self.resources {
            let resource = resource_lookup(reference.id)?;
            if resource.kind != reference.kind || resource.content_id()? != reference.id {
                return Err(Error::Integrity(
                    "descriptor resource identity or kind mismatch".into(),
                ));
            }
            resources.push(resource);
        }
        let package = EditPackage {
            project: self.project,
            branch: self.branch,
            request,
            reads: self.reads.clone(),
            resources,
        };
        package.validate(limits)?;
        Ok(package)
    }
    /// Derives exact signed commitments without fetching resource payloads.
    /// The caller MUST have checked each returned metadata leaf against its
    /// content hash. This method checks kind, exact declared-set transitive
    /// closure, acyclicity, and aggregate payload/edge budgets itself.
    pub fn edit_intent(
        &self,
        limits: Limits,
        blob_lookup: impl FnMut(ContentId) -> Result<Vec<u8>>,
        mut check_resource: impl FnMut(ContentId, ResourceKind) -> Result<ResourceMetadata>,
    ) -> Result<EditIntent> {
        let request = self.reconstruct_request(limits, blob_lookup)?;
        let mut metadata = Vec::with_capacity(self.resources.len());
        let mut payload_bytes = 0u64;
        let mut edges = 0usize;
        for reference in &self.resources {
            let item = check_resource(reference.id, reference.kind)?;
            if item.kind != reference.kind {
                return Err(Error::Integrity(
                    "descriptor resource metadata kind mismatch".into(),
                ));
            }
            validate_resource_shape(item.kind, item.payload_bytes, &item.dependencies)?;
            payload_bytes = payload_bytes
                .checked_add(item.payload_bytes)
                .ok_or(Error::Limit("total resource payload bytes"))?;
            edges = edges
                .checked_add(item.dependencies.len())
                .ok_or(Error::Limit("resource graph edges"))?;
            if payload_bytes > MAX_RESOURCE_BYTES as u64 {
                return Err(Error::Limit("total resource payload bytes"));
            }
            if edges > MAX_RESOURCE_EDGES {
                return Err(Error::Limit("resource graph edges"));
            }
            metadata.push(item);
        }
        let replacement_bytes = request.changes.iter().try_fold(0u64, |total, change| {
            total
                .checked_add(change.value.as_ref().map_or(0, |value| value.len() as u64))
                .ok_or(Error::Limit("replacement and resource bytes"))
        })?;
        if payload_bytes
            .checked_add(replacement_bytes)
            .ok_or(Error::Limit("replacement and resource bytes"))?
            > limits.max_commit_bytes as u64
        {
            return Err(Error::Limit("replacement and resource bytes"));
        }
        let ids = self
            .resources
            .iter()
            .map(|reference| reference.id)
            .collect::<Vec<_>>();
        check_dependency_graph(
            &ids,
            |index| metadata[index].kind,
            |index| &metadata[index].dependencies,
        )?;
        Ok(EditIntent {
            branch: self.branch,
            observed_base: self
                .request
                .expected_head
                .unwrap_or_else(|| empty_base(self.project, self.branch)),
            change_set: ContentId::hash(&request_bytes(self.project, &request, limits)?),
            read_set: ContentId::hash(&read_expectations_bytes(&self.reads)),
            resource_root: ContentId::hash(&resource_reference_bytes(
                self.resources
                    .iter()
                    .map(|reference| (reference.kind, reference.id)),
            )),
        })
    }
}
fn profile_limits() -> Limits {
    Limits {
        max_changes: MAX_READ_EXPECTATIONS,
        max_value_bytes: usize::MAX,
        max_commit_bytes: usize::MAX,
        max_message_bytes: 4096,
    }
}
struct BoundedWriter {
    bytes: Vec<u8>,
    overflow: bool,
}
impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .bytes
            .len()
            .checked_add(bytes.len())
            .is_none_or(|length| length > MAX_DESCRIPTOR_BYTES)
        {
            self.overflow = true;
            return Err(std::io::Error::other("descriptor byte bound exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn deserialize_profile<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<u16, D::Error> {
    let profile = u16::deserialize(d)?;
    if profile != DESCRIPTOR_PROFILE {
        return Err(serde::de::Error::custom(
            "unsupported edit descriptor profile",
        ));
    }
    Ok(profile)
}
fn deserialize_changes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<DescriptorChange>, D::Error> {
    bounded_sequence::<D, DescriptorChange, MAX_READ_EXPECTATIONS>(d)
}
fn deserialize_reads<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<ReadExpectation>, D::Error> {
    bounded_sequence::<D, ReadExpectation, MAX_READ_EXPECTATIONS>(d)
}
fn deserialize_resources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<ResourceDependency>, D::Error> {
    bounded_sequence::<D, ResourceDependency, MAX_RESOURCES>(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{MAX_RESOURCE_BYTES, MAX_RESOURCE_EDGES};
    use std::collections::BTreeMap;
    fn id(value: u8) -> ContentId {
        ContentId::from_bytes([value; 32])
    }
    fn element(value: u8) -> ElementId {
        ElementId::from_bytes([value; 16])
    }
    fn blob(bytes: &[u8]) -> Resource {
        Resource {
            kind: ResourceKind::Blob,
            bytes: bytes.to_vec(),
            dependencies: vec![],
        }
    }
    fn package() -> EditPackage {
        EditPackage {
            project: ProjectId::from_bytes([1; 16]),
            branch: BranchId::from_bytes([2; 16]),
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                message: "Add an opaque element".into(),
                changes: vec![Change {
                    element: element(4),
                    expected: None,
                    value: Some(b"abc".to_vec()),
                }],
            },
            reads: vec![ReadExpectation {
                element: element(4),
                expected: None,
            }],
            resources: vec![],
        }
    }
    fn resource_map(resources: &[Resource]) -> BTreeMap<ContentId, Resource> {
        resources
            .iter()
            .map(|resource| (resource.content_id().unwrap(), resource.clone()))
            .collect()
    }
    fn raw_blob(id: ContentId) -> Result<Vec<u8>> {
        if id == blob_id(b"abc") {
            Ok(b"abc".to_vec())
        } else {
            Err(Error::Missing(id))
        }
    }
    fn no_resources(id: ContentId, _: ResourceKind) -> Result<ResourceMetadata> {
        Err(Error::Missing(id))
    }

    #[test]
    fn normalized_descriptor_reconstructs_exact_transport_and_signed_preimages() {
        let mut package = package();
        let leaf = blob(b"texture");
        let manifest = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: leaf.content_id().unwrap(),
                kind: leaf.kind,
            }],
        };
        let map = resource_map(&[leaf, manifest]);
        package.resources = map.values().cloned().collect();
        let limits = Limits::default();
        let descriptor = EditDescriptor::from_package(&package, limits).unwrap();
        let bytes = descriptor.canonical_bytes().unwrap();
        assert_eq!(EditDescriptor::decode(&bytes).unwrap(), descriptor);
        let reconstructed = descriptor
            .reconstruct(limits, raw_blob, |id| {
                map.get(&id).cloned().ok_or(Error::Missing(id))
            })
            .unwrap();
        assert_eq!(
            package.canonical_bytes(limits).unwrap(),
            reconstructed.canonical_bytes(limits).unwrap()
        );
        let intent = descriptor
            .edit_intent(limits, raw_blob, |id, _| {
                map.get(&id)
                    .map(ResourceMetadata::from)
                    .ok_or(Error::Missing(id))
            })
            .unwrap();
        assert_eq!(intent, package.edit_intent(limits).unwrap());
        assert_ne!(
            descriptor.content_id().unwrap(),
            package.content_id(limits).unwrap()
        );
    }
    #[test]
    fn malformed_replacement_or_resource_leaves_cannot_be_substituted() {
        let mut package = package();
        package.resources = vec![blob(b"resource")];
        let descriptor = EditDescriptor::from_package(&package, Limits::default()).unwrap();
        assert!(
            descriptor
                .reconstruct_request(Limits::default(), |_| Ok(b"wrong".to_vec()))
                .is_err()
        );
        assert!(
            descriptor
                .reconstruct_request(Limits::default(), |id| Err(Error::Missing(id)))
                .is_err()
        );
        assert!(
            descriptor
                .reconstruct(Limits::default(), raw_blob, |_| Ok(blob(b"other")))
                .is_err()
        );
        assert!(
            descriptor
                .reconstruct(Limits::default(), raw_blob, |id| Err(Error::Missing(id)))
                .is_err()
        );
        assert!(
            descriptor
                .edit_intent(Limits::default(), raw_blob, no_resources)
                .is_err()
        );
        assert!(
            descriptor
                .edit_intent(Limits::default(), raw_blob, |_, _| Ok(ResourceMetadata {
                    kind: ResourceKind::Manifest,
                    payload_bytes: 0,
                    dependencies: vec![]
                }))
                .is_err()
        );
    }
    #[test]
    fn metadata_must_prove_exact_set_closure_types_and_acyclicity() {
        let mut descriptor = EditDescriptor::from_package(&package(), Limits::default()).unwrap();
        descriptor.resources = vec![ResourceDependency {
            id: id(1),
            kind: ResourceKind::Manifest,
        }];
        let missing = ResourceMetadata {
            kind: ResourceKind::Manifest,
            payload_bytes: 0,
            dependencies: vec![ResourceDependency {
                id: id(2),
                kind: ResourceKind::Blob,
            }],
        };
        assert!(matches!(
            descriptor.edit_intent(Limits::default(), raw_blob, |_, _| Ok(missing.clone())),
            Err(Error::Missing(_))
        ));
        descriptor.resources.push(ResourceDependency {
            id: id(2),
            kind: ResourceKind::Blob,
        });
        let intent = descriptor.edit_intent(Limits::default(), raw_blob, |resource, _| {
            Ok(if resource == id(1) {
                missing.clone()
            } else {
                ResourceMetadata {
                    kind: ResourceKind::Blob,
                    payload_bytes: 1,
                    dependencies: vec![],
                }
            })
        });
        assert!(intent.is_ok());
        descriptor.resources[1].kind = ResourceKind::Manifest;
        assert!(
            descriptor
                .edit_intent(Limits::default(), raw_blob, |resource, _| Ok(
                    if resource == id(1) {
                        missing.clone()
                    } else {
                        ResourceMetadata {
                            kind: ResourceKind::Manifest,
                            payload_bytes: 0,
                            dependencies: vec![],
                        }
                    }
                ))
                .is_err()
        );
        assert!(
            descriptor
                .edit_intent(Limits::default(), raw_blob, |resource, _| Ok(
                    ResourceMetadata {
                        kind: ResourceKind::Manifest,
                        payload_bytes: 0,
                        dependencies: vec![ResourceDependency {
                            id: if resource == id(1) { id(2) } else { id(1) },
                            kind: ResourceKind::Manifest
                        }]
                    }
                ))
                .is_err()
        );
    }
    #[test]
    fn metadata_aggregate_and_replacement_budgets_are_independent() {
        let mut descriptor = EditDescriptor::from_package(&package(), Limits::default()).unwrap();
        descriptor.resources = vec![
            ResourceDependency {
                id: id(1),
                kind: ResourceKind::Blob,
            },
            ResourceDependency {
                id: id(2),
                kind: ResourceKind::Blob,
            },
        ];
        assert!(matches!(
            descriptor.edit_intent(Limits::default(), raw_blob, |_, _| Ok(ResourceMetadata {
                kind: ResourceKind::Blob,
                payload_bytes: (MAX_RESOURCE_BYTES / 2 + 1) as u64,
                dependencies: vec![]
            })),
            Err(Error::Limit("total resource payload bytes"))
        ));
        let limits = Limits {
            max_commit_bytes: 6,
            ..Limits::default()
        };
        assert!(matches!(
            descriptor.edit_intent(limits, raw_blob, |_, _| Ok(ResourceMetadata {
                kind: ResourceKind::Blob,
                payload_bytes: 2,
                dependencies: vec![]
            })),
            Err(Error::Limit("replacement and resource bytes"))
        ));
        assert!(
            descriptor
                .edit_intent(Limits::default(), raw_blob, |_, _| Ok(ResourceMetadata {
                    kind: ResourceKind::Blob,
                    payload_bytes: 0,
                    dependencies: vec![ResourceDependency {
                        id: id(1),
                        kind: ResourceKind::Blob
                    }]
                }))
                .is_err()
        );
        descriptor.resources = (0..11u8)
            .map(|n| ResourceDependency {
                id: id(n),
                kind: ResourceKind::Manifest,
            })
            .collect();
        let dependencies = (0..MAX_RESOURCES)
            .map(|n| {
                let mut value = [0; 32];
                value[24..].copy_from_slice(&(n as u64).to_be_bytes());
                ResourceDependency {
                    id: ContentId::from_bytes(value),
                    kind: ResourceKind::Blob,
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(dependencies.len() * 11, MAX_RESOURCE_EDGES + 100_000);
        assert!(matches!(
            descriptor.edit_intent(Limits::default(), raw_blob, |_, _| Ok(ResourceMetadata {
                kind: ResourceKind::Manifest,
                payload_bytes: 0,
                dependencies: dependencies.clone()
            })),
            Err(Error::Limit("resource graph edges"))
        ));
    }
    #[test]
    fn large_shared_resource_intents_reuse_verified_metadata_without_body_fetch() {
        let mut package = package();
        package.resources = vec![blob(&vec![7; 8 << 20])];
        let descriptor = EditDescriptor::from_package(&package, Limits::default()).unwrap();
        let expected = package.edit_intent(Limits::default()).unwrap();
        let metadata = ResourceMetadata::from(&package.resources[0]);
        let resource_id = descriptor.resources[0].id;
        drop(package); // Payload is unavailable during every subsequent intent.
        let mut metadata_lookups = 0;
        for _ in 0..128 {
            assert_eq!(
                descriptor
                    .edit_intent(Limits::default(), raw_blob, |id, kind| {
                        assert_eq!(id, resource_id);
                        assert_eq!(kind, ResourceKind::Blob);
                        metadata_lookups += 1;
                        Ok(metadata.clone())
                    })
                    .unwrap(),
                expected
            );
        }
        assert_eq!(metadata_lookups, 128);
        assert!(descriptor.canonical_bytes().unwrap().len() < 2_000);
    }
    #[test]
    fn strict_canonical_json_profile_shape_order_and_limits() {
        let descriptor = EditDescriptor::from_package(&package(), Limits::default()).unwrap();
        let canonical = descriptor.canonical_bytes().unwrap();
        let mut spaced = vec![b' '];
        spaced.extend_from_slice(&canonical);
        assert!(EditDescriptor::decode(&spaced).is_err());
        let value = serde_json::to_value(&descriptor).unwrap();
        let mut invalid = vec![];
        let mut changed = value.clone();
        changed["profile"] = 2.into();
        invalid.push(changed);
        let mut changed = value.clone();
        changed["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = value.clone();
        changed["request"]["changes"][0]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = value.clone();
        changed["reads"][0]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = value;
        changed["request"]["changes"][0]["replacement_blob"] = "FF".into();
        invalid.push(changed);
        for value in invalid {
            assert!(EditDescriptor::decode(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        let mut bad = descriptor.clone();
        bad.reads.clear();
        assert!(bad.canonical_bytes().is_err());
        let mut bad = descriptor.clone();
        bad.request.changes.push(bad.request.changes[0].clone());
        assert!(bad.canonical_bytes().is_err());
        let mut bad = descriptor.clone();
        bad.request.message = "x".repeat(4097);
        assert!(bad.canonical_bytes().is_err());
        assert!(EditDescriptor::decode(&vec![0; MAX_DESCRIPTOR_BYTES + 1]).is_err());
        let mut writer = BoundedWriter {
            bytes: vec![0; MAX_DESCRIPTOR_BYTES],
            overflow: false,
        };
        assert!(writer.write_all(b"x").is_err());
        assert!(writer.overflow);
        assert_eq!(writer.bytes.len(), MAX_DESCRIPTOR_BYTES);
    }
    #[test]
    fn branch_binding_rejects_nonportable_names() {
        let mut binding = BranchBinding {
            name: "design/main".into(),
            branch: BranchId::from_bytes([2; 16]),
            domain: DomainId::from_bytes([3; 16]),
        };
        assert!(binding.validate().is_ok());
        binding.name = "../escape".into();
        assert!(binding.validate().is_err());
    }
    #[test]
    fn normalized_descriptor_independent_known_answer() {
        let descriptor = EditDescriptor::from_package(&package(), Limits::default()).unwrap();
        let canonical = descriptor.canonical_bytes().unwrap();
        assert_eq!(canonical.len(), 483);
        assert_eq!(
            descriptor.request.changes[0]
                .replacement_blob
                .unwrap()
                .to_string(),
            "54c2eac6103df05337147fc0fe83fc9f901b811497f40e8f8ee93b306bf98322"
        );
        assert_eq!(
            descriptor.content_id().unwrap().to_string(),
            "7d9422257563c9240a5dca5de137b442bdf93be7e58f589cb07abbed3cfdafd1"
        );
        assert_ne!(
            descriptor.content_id().unwrap(),
            ContentId::hash(&canonical)
        );
    }
}
