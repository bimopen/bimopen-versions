// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Exact preimages for an experimental opaque-element signed edit package.
//!
//! This module does not persist edits or assign verified revision authorship.
//! Every declared resource dependency is checked; it cannot infer undeclared
//! semantic dependencies from opaque element bytes. Callers must bound input
//! bytes before deserialization, then compare the derived intent with the exact
//! signed action before any atomic repository mutation.
use crate::draft::request_bytes;
use crate::identity::action::EditIntent;
use crate::{BranchId, CommitRequest, ContentId, ElementId, Error, Limits, ProjectId, Result};
use serde::{Deserialize, Serialize};
use std::marker::PhantomData;

pub const MAX_READ_EXPECTATIONS: usize = 100_000;
pub const MAX_RESOURCES: usize = 100_000;
pub const MAX_RESOURCE_EDGES: usize = 1_000_000;
/// Applies to each resource and to all resource payloads together. The existing
/// `Limits::max_commit_bytes` additionally bounds replacements plus resources.
pub const MAX_RESOURCE_BYTES: usize = 16 << 20;
pub const MAX_CANONICAL_RESOURCE_BYTES: usize = MAX_RESOURCE_BYTES + 128;
const PACKAGE_DOMAIN: &[u8] = b"bimv/edit-package/opaque-v1\0";
const READ_DOMAIN: &[u8] = b"bimv/edit-read-set/opaque-v1\0";
const RESOURCE_DOMAIN: &[u8] = b"bimv/edit-resource/opaque-v1\0";
const MANIFEST_DOMAIN: &[u8] = b"bimv/edit-resource-set/opaque-v1\0";
const EMPTY_BASE_DOMAIN: &[u8] = b"bimv/edit-empty-base/opaque-v1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadExpectation {
    pub element: ElementId,
    /// None means absence, including an absence required by an insertion.
    pub expected: Option<ContentId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// Exact owned bytes, without dependencies.
    Blob,
    /// A typed collection of resource references, without an opaque payload.
    Manifest,
}
impl ResourceKind {
    fn tag(self) -> u8 {
        match self {
            Self::Blob => 1,
            Self::Manifest => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceDependency {
    pub id: ContentId,
    pub kind: ResourceKind,
}

/// Its ID is derived from the exact kind, bytes, and dependency list, not from
/// a caller-supplied opaque hash. Dependencies use this same resource profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub kind: ResourceKind,
    #[serde(deserialize_with = "deserialize_resource_bytes")]
    pub bytes: Vec<u8>,
    #[serde(deserialize_with = "deserialize_dependencies")]
    pub dependencies: Vec<ResourceDependency>,
}
impl Resource {
    pub fn validate(&self) -> Result<()> {
        validate_resource_shape(self.kind, self.bytes.len() as u64, &self.dependencies)
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = Vec::new();
        self.append_canonical(&mut bytes);
        Ok(bytes)
    }

    /// Strict decoding of this resource profile. Callers loading a CAS leaf
    /// must additionally compare its content hash with the requested identity.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CANONICAL_RESOURCE_BYTES {
            return Err(Error::Limit("canonical resource bytes"));
        }
        let mut input = ResourceReader { bytes, at: 0 };
        if input.take(RESOURCE_DOMAIN.len())? != RESOURCE_DOMAIN {
            return Err(Error::Integrity("unsupported resource profile".into()));
        }
        let kind = decode_resource_kind(input.take(1)?[0])?;
        let length = input.count(MAX_RESOURCE_BYTES)?;
        if kind == ResourceKind::Manifest && length != 0 {
            return Err(Error::Integrity(
                "manifest resource has an opaque payload".into(),
            ));
        }
        let payload = input.take(length)?;
        let count = input.count(MAX_RESOURCES)?;
        if kind == ResourceKind::Blob && count != 0 {
            return Err(Error::Integrity("blob resource has dependencies".into()));
        }
        if input.bytes.len() - input.at
            != count
                .checked_mul(33)
                .ok_or(Error::Limit("resource dependency bytes"))?
        {
            return Err(Error::Integrity(
                "truncated or trailing resource bytes".into(),
            ));
        }
        let mut dependencies = Vec::with_capacity(count);
        for _ in 0..count {
            let dependency_kind = decode_resource_kind(input.take(1)?[0])?;
            let id =
                ContentId::from_bytes(input.take(32)?.try_into().expect("fixed resource identity"));
            dependencies.push(ResourceDependency {
                kind: dependency_kind,
                id,
            });
        }
        let value = Self {
            kind,
            bytes: payload.to_vec(),
            dependencies,
        };
        value.validate()?;
        if value.canonical_bytes()? != bytes {
            return Err(Error::Integrity("noncanonical resource encoding".into()));
        }
        Ok(value)
    }

    pub fn content_id(&self) -> Result<ContentId> {
        Ok(ContentId::hash(&self.canonical_bytes()?))
    }

    fn append_canonical(&self, bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(RESOURCE_DOMAIN);
        bytes.push(self.kind.tag());
        put_bytes(bytes, &self.bytes);
        put_count(bytes, self.dependencies.len());
        for dependency in &self.dependencies {
            bytes.push(dependency.kind.tag());
            bytes.extend_from_slice(dependency.id.as_bytes());
        }
    }
}

pub(crate) fn validate_resource_shape(
    kind: ResourceKind,
    payload_bytes: u64,
    dependencies: &[ResourceDependency],
) -> Result<()> {
    if payload_bytes > MAX_RESOURCE_BYTES as u64 {
        return Err(Error::Limit("resource payload bytes"));
    }
    if dependencies.len() > MAX_RESOURCES {
        return Err(Error::Limit("dependencies per resource"));
    }
    if dependencies.windows(2).any(|pair| pair[0].id >= pair[1].id) {
        return Err(Error::Invalid(
            "resource dependencies must be unique and ascending".into(),
        ));
    }
    match kind {
        ResourceKind::Blob if !dependencies.is_empty() => Err(Error::Invalid(
            "blob resources cannot declare dependencies".into(),
        )),
        ResourceKind::Manifest if payload_bytes != 0 => Err(Error::Invalid(
            "manifest resources cannot carry opaque bytes".into(),
        )),
        _ => Ok(()),
    }
}

struct ResourceReader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> ResourceReader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(length)
            .ok_or(Error::Limit("resource field bytes"))?;
        let result = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| Error::Integrity("truncated resource field".into()))?;
        self.at = end;
        Ok(result)
    }
    fn count(&mut self, max: usize) -> Result<usize> {
        let value = u64::from_be_bytes(self.take(8)?.try_into().expect("fixed resource length"));
        let value =
            usize::try_from(value).map_err(|_| Error::Limit("resource field address space"))?;
        if value > max {
            return Err(Error::Limit("resource field count"));
        }
        Ok(value)
    }
}
fn decode_resource_kind(tag: u8) -> Result<ResourceKind> {
    match tag {
        1 => Ok(ResourceKind::Blob),
        2 => Ok(ResourceKind::Manifest),
        _ => Err(Error::Integrity("unknown resource kind".into())),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditPackage {
    pub project: ProjectId,
    pub branch: BranchId,
    pub request: CommitRequest,
    #[serde(deserialize_with = "deserialize_reads")]
    pub reads: Vec<ReadExpectation>,
    /// All entries are explicitly declared members of the committed resource
    /// set, ordered by derived content ID. Each transitive reference must also
    /// be present. No implicit external resource lookup is performed.
    #[serde(deserialize_with = "deserialize_resources")]
    pub resources: Vec<Resource>,
}

struct Checked {
    request: Vec<u8>,
    resource_ids: Vec<ContentId>,
}

impl EditPackage {
    pub fn validate(&self, limits: Limits) -> Result<()> {
        self.checked(limits).map(|_| ())
    }

    /// The request preimage includes project, transaction, branch name, base,
    /// message, write expectations, and exact replacement bytes. The stable
    /// BranchId is additionally bound by the package and derived EditIntent.
    pub fn canonical_bytes(&self, limits: Limits) -> Result<Vec<u8>> {
        let checked = self.checked(limits)?;
        let mut bytes = PACKAGE_DOMAIN.to_vec();
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.branch.as_bytes());
        put_bytes(&mut bytes, &checked.request);
        put_bytes(&mut bytes, &self.read_set_bytes());
        put_count(&mut bytes, self.resources.len());
        for resource in &self.resources {
            let canonical = resource.canonical_bytes()?;
            put_bytes(&mut bytes, &canonical);
        }
        Ok(bytes)
    }

    pub fn content_id(&self, limits: Limits) -> Result<ContentId> {
        Ok(ContentId::hash(&self.canonical_bytes(limits)?))
    }

    /// Derived from validated preimages. This does not verify a signature,
    /// policy, current branch mapping, or actual repository read values.
    pub fn edit_intent(&self, limits: Limits) -> Result<EditIntent> {
        let checked = self.checked(limits)?;
        Ok(EditIntent {
            branch: self.branch,
            observed_base: self
                .request
                .expected_head
                .unwrap_or_else(|| empty_base(self.project, self.branch)),
            read_set: ContentId::hash(&self.read_set_bytes()),
            change_set: ContentId::hash(&checked.request),
            resource_root: ContentId::hash(&self.resource_set_bytes(&checked.resource_ids)),
        })
    }

    fn checked(&self, limits: Limits) -> Result<Checked> {
        // Check aggregate counts and payload budgets before canonical copies or
        // hashing. Bounds apply equally to manually constructed Rust values.
        if self.reads.len() > MAX_READ_EXPECTATIONS {
            return Err(Error::Limit("edit read expectations"));
        }
        if self.resources.len() > MAX_RESOURCES {
            return Err(Error::Limit("edit resources"));
        }
        if self
            .request
            .changes
            .windows(2)
            .any(|pair| pair[0].element >= pair[1].element)
        {
            return Err(Error::Invalid(
                "signed edit writes must be unique and ascending".into(),
            ));
        }
        if self
            .reads
            .windows(2)
            .any(|pair| pair[0].element >= pair[1].element)
        {
            return Err(Error::Invalid(
                "edit reads must be unique and ascending".into(),
            ));
        }
        let mut resource_bytes = 0usize;
        let mut edges = 0usize;
        for resource in &self.resources {
            resource.validate()?;
            resource_bytes = resource_bytes
                .checked_add(resource.bytes.len())
                .ok_or(Error::Limit("resource payload bytes"))?;
            edges = edges
                .checked_add(resource.dependencies.len())
                .ok_or(Error::Limit("resource graph edges"))?;
            if resource_bytes > MAX_RESOURCE_BYTES {
                return Err(Error::Limit("total resource payload bytes"));
            }
            if edges > MAX_RESOURCE_EDGES {
                return Err(Error::Limit("resource graph edges"));
            }
        }
        let replacement_bytes = self
            .request
            .changes
            .iter()
            .try_fold(0usize, |total, change| {
                total
                    .checked_add(change.value.as_ref().map_or(0, Vec::len))
                    .ok_or(Error::Limit("replacement and resource bytes"))
            })?;
        if replacement_bytes
            .checked_add(resource_bytes)
            .ok_or(Error::Limit("replacement and resource bytes"))?
            > limits.max_commit_bytes
        {
            return Err(Error::Limit("replacement and resource bytes"));
        }
        let request = request_bytes(self.project, &self.request, limits)?;
        let mut read_index = 0usize;
        for change in &self.request.changes {
            while read_index < self.reads.len() && self.reads[read_index].element < change.element {
                read_index += 1;
            }
            let read = self.reads.get(read_index).ok_or_else(|| {
                Error::Invalid("every signed write requires a matching read expectation".into())
            })?;
            if read.element != change.element || read.expected != change.expected {
                return Err(Error::Invalid(
                    "write and read expectations disagree".into(),
                ));
            }
        }
        let resource_ids = self
            .resources
            .iter()
            .map(Resource::content_id)
            .collect::<Result<Vec<_>>>()?;
        if resource_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(Error::Invalid(
                "resources must have unique ascending derived content IDs".into(),
            ));
        }
        check_graph(&self.resources, &resource_ids)?;
        Ok(Checked {
            request,
            resource_ids,
        })
    }

    fn read_set_bytes(&self) -> Vec<u8> {
        read_expectations_bytes(&self.reads)
    }
    fn resource_set_bytes(&self, ids: &[ContentId]) -> Vec<u8> {
        resource_reference_bytes(
            self.resources
                .iter()
                .zip(ids)
                .map(|(resource, id)| (resource.kind, *id)),
        )
    }
}

pub(crate) fn read_expectations_bytes(reads: &[ReadExpectation]) -> Vec<u8> {
    let mut bytes = READ_DOMAIN.to_vec();
    put_count(&mut bytes, reads.len());
    for read in reads {
        bytes.extend_from_slice(read.element.as_bytes());
        match read.expected {
            Some(id) => {
                bytes.push(1);
                bytes.extend_from_slice(id.as_bytes());
            }
            None => bytes.push(0),
        }
    }
    bytes
}
pub(crate) fn resource_reference_bytes(
    resources: impl ExactSizeIterator<Item = (ResourceKind, ContentId)>,
) -> Vec<u8> {
    let mut bytes = MANIFEST_DOMAIN.to_vec();
    put_count(&mut bytes, resources.len());
    for (kind, id) in resources {
        bytes.push(kind.tag());
        bytes.extend_from_slice(id.as_bytes());
    }
    bytes
}

/// Explicit commitment for a branch with no revision; never an arbitrary zero
/// sentinel. This does not create a revision or assert branch existence.
pub fn empty_base(project: ProjectId, branch: BranchId) -> ContentId {
    let mut bytes = EMPTY_BASE_DOMAIN.to_vec();
    bytes.extend_from_slice(project.as_bytes());
    bytes.extend_from_slice(branch.as_bytes());
    ContentId::hash(&bytes)
}

/// Iterative color traversal visits each edge once with binary-search lookups:
/// O((V + E) log V) time, O(V) traversal memory, no recursion or quadratic scan.
fn check_graph(resources: &[Resource], ids: &[ContentId]) -> Result<()> {
    check_dependency_graph(
        ids,
        |index| resources[index].kind,
        |index| &resources[index].dependencies,
    )
}
pub(crate) fn check_dependency_graph<'a>(
    ids: &[ContentId],
    kind: impl Fn(usize) -> ResourceKind,
    dependencies: impl Fn(usize) -> &'a [ResourceDependency],
) -> Result<()> {
    let mut colors = vec![0u8; ids.len()];
    let mut stack = Vec::<(usize, usize)>::new();
    for start in 0..ids.len() {
        if colors[start] != 0 {
            continue;
        }
        colors[start] = 1;
        stack.push((start, 0));
        while let Some(&(index, next)) = stack.last() {
            if next == dependencies(index).len() {
                colors[index] = 2;
                stack.pop();
                continue;
            }
            stack.last_mut().expect("checked nonempty stack").1 += 1;
            let dependency = &dependencies(index)[next];
            let child = ids
                .binary_search(&dependency.id)
                .map_err(|_| Error::Missing(dependency.id))?;
            if kind(child) != dependency.kind {
                return Err(Error::Invalid("resource dependency type mismatch".into()));
            }
            match colors[child] {
                1 => return Err(Error::Invalid("cyclic resource dependency graph".into())),
                0 => {
                    colors[child] = 1;
                    stack.push((child, 0));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn put_count(out: &mut Vec<u8>, count: usize) {
    out.extend_from_slice(&(count as u64).to_be_bytes());
}
fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_count(out, bytes.len());
    out.extend_from_slice(bytes);
}

pub(crate) fn bounded_sequence<'de, D, T, const MAX: usize>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Visitor<T, const MAX: usize>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MAX: usize> serde::de::Visitor<'de> for Visitor<T, MAX> {
        type Value = Vec<T>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "a sequence with at most {MAX} entries")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            if sequence.size_hint().is_some_and(|hint| hint > MAX) {
                return Err(serde::de::Error::custom(
                    "edit package sequence exceeds bound",
                ));
            }
            let mut values = Vec::new();
            loop {
                if values.len() == MAX {
                    // Reject an additional entry without constructing its
                    // potentially large nested byte vectors.
                    if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
                        return Err(serde::de::Error::custom(
                            "edit package sequence exceeds bound",
                        ));
                    }
                    return Ok(values);
                }
                match sequence.next_element()? {
                    Some(value) => values.push(value),
                    None => return Ok(values),
                }
            }
        }
    }
    deserializer.deserialize_seq(Visitor::<T, MAX>(PhantomData))
}
fn deserialize_reads<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<ReadExpectation>, D::Error> {
    bounded_sequence::<D, ReadExpectation, MAX_READ_EXPECTATIONS>(d)
}
fn deserialize_resources<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Resource>, D::Error> {
    bounded_sequence::<D, Resource, MAX_RESOURCES>(d)
}
fn deserialize_dependencies<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<ResourceDependency>, D::Error> {
    bounded_sequence::<D, ResourceDependency, MAX_RESOURCES>(d)
}
fn deserialize_resource_bytes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<u8>, D::Error> {
    bounded_sequence::<D, u8, MAX_RESOURCE_BYTES>(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, TransactionId};

    fn id(value: u8) -> ContentId {
        ContentId::from_bytes([value; 32])
    }
    fn element(value: u8) -> ElementId {
        ElementId::from_bytes([value; 16])
    }
    fn package() -> EditPackage {
        EditPackage {
            project: ProjectId::from_bytes([1; 16]),
            branch: BranchId::from_bytes([2; 16]),
            request: CommitRequest {
                branch: "main".into(),
                transaction: TransactionId::from_bytes([3; 16]),
                expected_head: None,
                changes: vec![Change {
                    element: element(4),
                    expected: None,
                    value: Some(b"abc".to_vec()),
                }],
                message: "Add an opaque element".into(),
            },
            reads: vec![ReadExpectation {
                element: element(4),
                expected: None,
            }],
            resources: vec![],
        }
    }
    fn blob(bytes: &[u8]) -> Resource {
        Resource {
            kind: ResourceKind::Blob,
            bytes: bytes.to_vec(),
            dependencies: vec![],
        }
    }
    fn dependency(resource: &Resource) -> ResourceDependency {
        ResourceDependency {
            id: resource.content_id().unwrap(),
            kind: resource.kind,
        }
    }
    fn manifest(mut dependencies: Vec<ResourceDependency>) -> Resource {
        dependencies.sort_by_key(|dependency| dependency.id);
        Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies,
        }
    }
    fn ordered(resources: Vec<Resource>) -> Vec<Resource> {
        let mut pairs: Vec<_> = resources
            .into_iter()
            .map(|resource| (resource.content_id().unwrap(), resource))
            .collect();
        pairs.sort_by_key(|pair| pair.0);
        pairs.into_iter().map(|pair| pair.1).collect()
    }

    #[test]
    fn exact_intent_commits_request_preimage_and_scoped_empty_base() {
        let package = package();
        let limits = Limits::default();
        let intent = package.edit_intent(limits).unwrap();
        assert_eq!(
            intent.change_set,
            ContentId::hash(&request_bytes(package.project, &package.request, limits).unwrap())
        );
        assert_eq!(
            intent.observed_base,
            empty_base(package.project, package.branch)
        );
        assert_ne!(intent.observed_base, id(0));
        let mut changed = package.clone();
        changed.project = ProjectId::from_bytes([9; 16]);
        assert_ne!(
            intent.observed_base,
            changed.edit_intent(limits).unwrap().observed_base
        );
        let mut changed = package.clone();
        changed.branch = BranchId::from_bytes([9; 16]);
        assert_ne!(
            intent.observed_base,
            changed.edit_intent(limits).unwrap().observed_base
        );
        let mut changed = package;
        changed.request.expected_head = Some(id(9));
        assert_eq!(changed.edit_intent(limits).unwrap().observed_base, id(9));
    }

    #[test]
    fn mutable_request_fields_cannot_reuse_the_changeset_commitment() {
        let original = package();
        let original_intent = original.edit_intent(Limits::default()).unwrap();
        let mut variants = vec![];
        let mut changed = original.clone();
        changed.request.message.push('!');
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.branch = "other".into();
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.transaction = TransactionId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.expected_head = Some(id(99));
        variants.push(changed);
        let mut changed = original.clone();
        changed.project = ProjectId::from_bytes([99; 16]);
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.changes[0].value = Some(b"abd".to_vec());
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.changes[0].expected = Some(id(99));
        changed.reads[0].expected = Some(id(99));
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.changes[0].element = element(99);
        changed.reads[0].element = element(99);
        variants.push(changed);
        let mut changed = original.clone();
        changed.request.changes[0].value = None;
        variants.push(changed);
        for changed in variants {
            assert_ne!(
                original_intent.change_set,
                changed.edit_intent(Limits::default()).unwrap().change_set
            );
            assert_ne!(
                original.content_id(Limits::default()).unwrap(),
                changed.content_id(Limits::default()).unwrap()
            );
        }
        let mut empty = original.clone();
        empty.request.changes[0].value = Some(vec![]);
        let mut absent = original;
        absent.request.changes[0].value = None;
        assert_ne!(
            empty.edit_intent(Limits::default()).unwrap().change_set,
            absent.edit_intent(Limits::default()).unwrap().change_set
        );
    }

    #[test]
    fn reads_are_exact_sorted_unique_and_cover_all_write_expectations() {
        let original = package();
        let mut additional = original.clone();
        additional.reads.push(ReadExpectation {
            element: element(5),
            expected: Some(id(5)),
        });
        let intent = original.edit_intent(Limits::default()).unwrap();
        let changed = additional.edit_intent(Limits::default()).unwrap();
        assert_ne!(intent.read_set, changed.read_set);
        assert_eq!(intent.change_set, changed.change_set);
        let mut missing = original.clone();
        missing.reads.clear();
        assert!(missing.validate(Limits::default()).is_err());
        let mut inconsistent = original.clone();
        inconsistent.reads[0].expected = Some(id(7));
        assert!(inconsistent.validate(Limits::default()).is_err());
        let mut duplicate = original.clone();
        duplicate.reads.push(duplicate.reads[0].clone());
        assert!(duplicate.validate(Limits::default()).is_err());
        additional.reads.reverse();
        assert!(additional.validate(Limits::default()).is_err());
        let mut writes = original.clone();
        writes.request.changes.push(Change {
            element: element(3),
            expected: None,
            value: None,
        });
        writes.reads.insert(
            0,
            ReadExpectation {
                element: element(3),
                expected: None,
            },
        );
        assert!(writes.validate(Limits::default()).is_err());
        let mut duplicate_write = original;
        duplicate_write
            .request
            .changes
            .push(duplicate_write.request.changes[0].clone());
        assert!(duplicate_write.validate(Limits::default()).is_err());
    }

    #[test]
    fn declared_transitive_resources_are_typed_complete_and_content_bound() {
        let a = blob(b"texture A");
        let b = blob(b"texture B");
        let first = manifest(vec![dependency(&a)]);
        let second = manifest(vec![dependency(&a), dependency(&b)]);
        let top = manifest(vec![dependency(&first), dependency(&second)]);
        let mut package = package();
        package.resources = ordered(vec![
            a.clone(),
            b.clone(),
            first.clone(),
            second.clone(),
            top,
        ]);
        let intent = package.edit_intent(Limits::default()).unwrap();
        let mut changed = package.clone();
        changed
            .resources
            .iter_mut()
            .find(|resource| resource.kind == ResourceKind::Blob)
            .unwrap()
            .bytes
            .push(1);
        assert!(changed.validate(Limits::default()).is_err());
        let mut incomplete = package.clone();
        incomplete
            .resources
            .retain(|resource| resource.content_id().unwrap() != a.content_id().unwrap());
        assert!(matches!(
            incomplete.validate(Limits::default()),
            Err(Error::Missing(_))
        ));
        let mut wrong_type = dependency(&a);
        wrong_type.kind = ResourceKind::Manifest;
        let mut mismatch = package.clone();
        mismatch.resources = ordered(vec![a.clone(), manifest(vec![wrong_type])]);
        assert!(mismatch.validate(Limits::default()).is_err());
        let mut replacement = package.clone();
        replacement.resources = vec![blob(b"different texture")];
        assert_ne!(
            intent.resource_root,
            replacement
                .edit_intent(Limits::default())
                .unwrap()
                .resource_root
        );
        assert_eq!(
            intent.change_set,
            replacement
                .edit_intent(Limits::default())
                .unwrap()
                .change_set
        );
        // Resource identity is explicitly distinct from an opaque element blob.
        assert_ne!(a.content_id().unwrap(), crate::draft::blob_id(&a.bytes));
        assert_ne!(
            blob(b"").content_id().unwrap(),
            manifest(vec![]).content_id().unwrap()
        );
    }

    #[test]
    fn resource_order_duplicates_and_invalid_payload_shapes_are_rejected() {
        let a = blob(b"A");
        let b = blob(b"B");
        let mut package = package();
        package.resources = ordered(vec![a.clone(), b]);
        package.resources.reverse();
        assert!(package.validate(Limits::default()).is_err());
        package.resources = vec![a.clone(), a.clone()];
        assert!(package.validate(Limits::default()).is_err());
        let mut invalid_blob = a.clone();
        invalid_blob.dependencies = vec![dependency(&a)];
        assert!(invalid_blob.validate().is_err());
        let mut invalid_manifest = manifest(vec![]);
        invalid_manifest.bytes = vec![0];
        assert!(invalid_manifest.validate().is_err());
        let duplicate = manifest(vec![dependency(&a), dependency(&a)]);
        assert!(duplicate.validate().is_err());
        let a_dep = dependency(&a);
        let mut deps = vec![
            a_dep.clone(),
            ResourceDependency {
                id: id(99),
                kind: ResourceKind::Blob,
            },
        ];
        deps.sort_by_key(|dependency| dependency.id);
        deps.reverse();
        assert!(
            Resource {
                kind: ResourceKind::Manifest,
                bytes: vec![],
                dependencies: deps
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn iterative_graph_checker_rejects_cycles_even_with_synthetic_object_ids() {
        // Cryptographic content addressing makes a valid cycle infeasible to
        // construct. Exercise graph safety independently with synthetic IDs.
        let a = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: id(2),
                kind: ResourceKind::Manifest,
            }],
        };
        let b = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: id(1),
                kind: ResourceKind::Manifest,
            }],
        };
        assert!(check_graph(&[a, b], &[id(1), id(2)]).is_err());
        let self_reference = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies: vec![ResourceDependency {
                id: id(1),
                kind: ResourceKind::Manifest,
            }],
        };
        assert!(check_graph(&[self_reference], &[id(1)]).is_err());
    }

    #[test]
    fn large_resource_chain_has_bounded_iterative_traversal() {
        let mut resources = vec![blob(b"leaf")];
        let mut previous = dependency(&resources[0]);
        for _ in 0..5_000 {
            let resource = manifest(vec![previous]);
            previous = dependency(&resource);
            resources.push(resource);
        }
        let mut package = package();
        package.resources = ordered(resources);
        assert!(package.validate(Limits::default()).is_ok());
    }

    #[test]
    fn aggregate_resource_and_replacement_budget_is_enforced_before_hashing() {
        let mut package = package();
        package.resources = vec![blob(b"1234")];
        let mut limits = Limits {
            max_commit_bytes: 6,
            ..Limits::default()
        };
        assert!(matches!(
            package.validate(limits),
            Err(Error::Limit("replacement and resource bytes"))
        ));
        limits.max_commit_bytes = 7;
        assert!(package.validate(limits).is_ok());
        let mut big = package.clone();
        big.resources = vec![blob(&vec![0; MAX_RESOURCE_BYTES + 1])];
        assert!(matches!(
            big.validate(Limits::default()),
            Err(Error::Limit("resource payload bytes"))
        ));
        let mut many = package.clone();
        many.reads = vec![
            ReadExpectation {
                element: element(1),
                expected: None
            };
            MAX_READ_EXPECTATIONS + 1
        ];
        assert!(matches!(
            many.validate(Limits::default()),
            Err(Error::Limit("edit read expectations"))
        ));
        let mut resources = package;
        resources.resources = vec![blob(b""); MAX_RESOURCES + 1];
        assert!(matches!(
            resources.validate(Limits::default()),
            Err(Error::Limit("edit resources"))
        ));
    }

    #[test]
    fn resource_payload_sum_and_graph_edge_sum_have_independent_caps() {
        let mut package = package();
        let large_a = blob(&vec![0; MAX_RESOURCE_BYTES / 2 + 1]);
        let large_b = blob(&vec![1; MAX_RESOURCE_BYTES / 2 + 1]);
        package.resources = vec![large_a, large_b];
        let limits = Limits {
            max_commit_bytes: usize::MAX,
            ..Limits::default()
        };
        assert!(matches!(
            package.validate(limits),
            Err(Error::Limit("total resource payload bytes"))
        ));
        let dependencies: Vec<_> = (0..MAX_RESOURCES)
            .map(|i| {
                let mut bytes = [0; 32];
                bytes[24..].copy_from_slice(&(i as u64).to_be_bytes());
                ResourceDependency {
                    id: ContentId::from_bytes(bytes),
                    kind: ResourceKind::Blob,
                }
            })
            .collect();
        let resource = Resource {
            kind: ResourceKind::Manifest,
            bytes: vec![],
            dependencies,
        };
        package.resources = vec![resource; MAX_RESOURCE_EDGES / MAX_RESOURCES + 1];
        assert!(matches!(
            package.validate(limits),
            Err(Error::Limit("resource graph edges"))
        ));
    }

    #[test]
    fn strict_json_roundtrip_and_bounded_sequence_visitors() {
        let mut package = package();
        package.resources = vec![blob(b"resource")];
        let bytes = package.canonical_bytes(Limits::default()).unwrap();
        let json = serde_json::to_value(&package).unwrap();
        let decoded: EditPackage = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(decoded.canonical_bytes(Limits::default()).unwrap(), bytes);
        let mut invalid = vec![];
        let mut changed = json.clone();
        changed["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = json.clone();
        changed["request"]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = json.clone();
        changed["reads"][0]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = json.clone();
        changed["resources"][0]["unknown"] = true.into();
        invalid.push(changed);
        let mut changed = json.clone();
        changed["resources"][0]["kind"] = "unknown".into();
        invalid.push(changed);
        let mut changed = json;
        changed["resources"][0]["bytes"] = serde_json::json!([256]);
        invalid.push(changed);
        for changed in invalid {
            assert!(serde_json::from_value::<EditPackage>(changed).is_err());
        }
        let sequence = serde::de::value::SeqDeserializer::<_, serde::de::value::Error>::new(
            [1u8, 2, 3].into_iter(),
        );
        assert!(bounded_sequence::<_, u8, 2>(sequence).is_err());
        let sequence = serde::de::value::SeqDeserializer::<_, serde::de::value::Error>::new(
            [1u8, 2].into_iter(),
        );
        assert_eq!(bounded_sequence::<_, u8, 2>(sequence).unwrap(), vec![1, 2]);
    }

    #[test]
    fn existing_draft_limits_and_portable_branch_validation_still_apply() {
        let mut package = package();
        package.request.branch = "../escape".into();
        assert!(package.validate(Limits::default()).is_err());
        package.request.branch = "main".into();
        assert!(matches!(
            package.validate(Limits {
                max_value_bytes: 2,
                ..Limits::default()
            }),
            Err(Error::Limit("element value bytes"))
        ));
        assert!(matches!(
            package.validate(Limits {
                max_changes: 0,
                ..Limits::default()
            }),
            Err(Error::Limit("changes per commit"))
        ));
        assert!(matches!(
            package.validate(Limits {
                max_message_bytes: 0,
                ..Limits::default()
            }),
            Err(Error::Limit("message bytes"))
        ));
    }
    #[test]
    fn opaque_profile_one_independent_known_answers() {
        let package = package();
        let intent = package.edit_intent(Limits::default()).unwrap();
        // Independently assembled domain-separated, fixed-endian preimages.
        assert_eq!(
            intent.change_set.to_string(),
            "c0d267ad6e543c52f112685d75e9aadd849e6151b87b975deb335b896d6b3606"
        );
        assert_eq!(
            intent.read_set.to_string(),
            "1314d29839f87ec41d11ca5b163b1567e7e831332a2e2d5db89894a009d1b0e0"
        );
        assert_eq!(
            intent.resource_root.to_string(),
            "9570871014ea4e7508642cc4723ca2d67b7c1a9fc49076ac5882fec3e379f133"
        );
        assert_eq!(
            intent.observed_base.to_string(),
            "db4adacb00f191462422345d0cf531240526fa7119ce2a68c8cf5ea471ebb274"
        );
        assert_eq!(
            package.canonical_bytes(Limits::default()).unwrap().len(),
            277
        );
        assert_eq!(
            package.content_id(Limits::default()).unwrap().to_string(),
            "ddf21c5e42af1ffac97efb90a144762ba47e812907b4bc0d30cd65a1b8105832"
        );
        assert_eq!(
            blob(b"asset").content_id().unwrap().to_string(),
            "c672c779568780bb8c23d705c7c59e01fac0a815b52ac06db4bbc7067ebee27e"
        );
    }
    #[test]
    fn resource_binary_roundtrip_rejects_malformed_fields_and_trailing_bytes() {
        let leaf = blob(b"asset");
        let graph = manifest(vec![dependency(&leaf)]);
        for resource in [&leaf, &graph, &blob(b""), &manifest(vec![])] {
            let canonical = resource.canonical_bytes().unwrap();
            let decoded = Resource::from_canonical_bytes(&canonical).unwrap();
            assert_eq!(&decoded, resource);
            assert_eq!(decoded.content_id().unwrap(), ContentId::hash(&canonical));
            for length in [0, RESOURCE_DOMAIN.len(), canonical.len() - 1] {
                assert!(Resource::from_canonical_bytes(&canonical[..length]).is_err());
            }
            let mut trailing = canonical.clone();
            trailing.push(0);
            assert!(Resource::from_canonical_bytes(&trailing).is_err());
        }
        let canonical = leaf.canonical_bytes().unwrap();
        let mut unknown = canonical.clone();
        unknown[RESOURCE_DOMAIN.len()] = 3;
        assert!(Resource::from_canonical_bytes(&unknown).is_err());
        let mut huge = canonical.clone();
        huge[RESOURCE_DOMAIN.len() + 1..RESOURCE_DOMAIN.len() + 9].fill(255);
        assert!(Resource::from_canonical_bytes(&huge).is_err());
        let mut wrong_shape = canonical.clone();
        wrong_shape[RESOURCE_DOMAIN.len()] = 2;
        assert!(Resource::from_canonical_bytes(&wrong_shape).is_err());
        let mut changed = canonical;
        changed[RESOURCE_DOMAIN.len() + 9] ^= 1;
        let decoded = Resource::from_canonical_bytes(&changed).unwrap();
        // Valid different content must not be accepted under the original CAS key.
        assert_ne!(decoded.content_id().unwrap(), leaf.content_id().unwrap());
        let mut unsorted = graph.canonical_bytes().unwrap();
        let count_at = RESOURCE_DOMAIN.len() + 9;
        unsorted[count_at..count_at + 8].copy_from_slice(&2u64.to_be_bytes());
        unsorted.extend_from_within(unsorted.len() - 33..);
        assert!(Resource::from_canonical_bytes(&unsorted).is_err());
        assert!(matches!(
            Resource::from_canonical_bytes(&vec![0; MAX_CANONICAL_RESOURCE_BYTES + 1]),
            Err(Error::Limit("canonical resource bytes"))
        ));
    }
}
