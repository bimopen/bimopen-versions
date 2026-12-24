// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded resume data; decoding never creates a native inventory or admission proof.
use super::{PinnedReplicaInventory, ReplicaInventoryCursor, ReplicaInventoryKey};
use crate::{ContentId, Error, NodeId, ProjectId, Result, TransactionId};
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"GBRCP001";
const HEADER: usize = 76;
const MAX_BYTES: usize = HEADER + 128;

/// Reopening always captures and completely verifies a new native snapshot.
/// This checkpoint is a navigation hint, not evidence that a receiver stored
/// earlier rows, authenticated a participant, or admitted any content.
#[derive(Clone, Debug)]
pub struct ReplicaInventoryCheckpoint {
    project: ProjectId,
    replica: NodeId,
    commitment: ContentId,
    dag: bool,
    events: bool,
    after: Option<ReplicaInventoryKey>,
}
impl ReplicaInventoryCheckpoint {
    pub fn project(&self) -> ProjectId {
        self.project
    }
    pub fn replica(&self) -> NodeId {
        self.replica
    }
    pub fn commitment(&self) -> ContentId {
        self.commitment
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.events && !self.dag {
            return Err(Error::Invalid("checkpoint capability combination".into()));
        }
        let (tag, key): (u8, &[u8]) = match &self.after {
            None => (0, &[]),
            Some(ReplicaInventoryKey::Object(id)) => (1, id.as_bytes()),
            Some(ReplicaInventoryKey::Reference(name)) => {
                crate::draft::branch_name(name)?;
                (2, name.as_bytes())
            }
            Some(ReplicaInventoryKey::Transaction(id)) => (3, id.as_bytes()),
            Some(ReplicaInventoryKey::RefEvent(id)) => {
                if !self.events {
                    return Err(Error::Invalid("checkpoint event capability".into()));
                }
                (4, id.as_bytes())
            }
        };
        if key.len() > 128 {
            return Err(Error::Limit("inventory checkpoint key bytes"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(HEADER + key.len())
            .map_err(|_| Error::Limit("inventory checkpoint allocation"))?;
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(self.project.as_bytes());
        bytes.extend_from_slice(self.replica.as_bytes());
        bytes.extend_from_slice(self.commitment.as_bytes());
        bytes.push(u8::from(self.dag) | (u8::from(self.events) << 1));
        bytes.push(tag);
        bytes.extend_from_slice(&(key.len() as u16).to_be_bytes());
        bytes.extend_from_slice(key);
        Ok(bytes)
    }
    /// Strict complete framing and length checks precede the only owned string.
    /// All fields remain claims until resume on an actual fully verified owner.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER || bytes.len() > MAX_BYTES || &bytes[..8] != MAGIC {
            return Err(Error::Integrity(
                "unsupported inventory checkpoint framing".into(),
            ));
        }
        let flags = bytes[72];
        if !matches!(flags, 0 | 1 | 3) {
            return Err(Error::Integrity("inventory checkpoint capabilities".into()));
        }
        let count = usize::from(u16::from_be_bytes(
            bytes[74..76].try_into().expect("fixed field"),
        ));
        if HEADER.checked_add(count) != Some(bytes.len()) {
            return Err(Error::Integrity("inventory checkpoint key length".into()));
        }
        let key = &bytes[HEADER..];
        let after = match (bytes[73], key.len()) {
            (0, 0) => None,
            (1, 32) => Some(ReplicaInventoryKey::Object(ContentId::from_bytes(
                key.try_into().expect("checked key"),
            ))),
            (2, 1..=128) => {
                let name = std::str::from_utf8(key)
                    .map_err(|_| Error::Integrity("inventory checkpoint UTF-8".into()))?;
                crate::draft::branch_name(name)?;
                let mut owned = String::new();
                owned
                    .try_reserve_exact(name.len())
                    .map_err(|_| Error::Limit("inventory checkpoint allocation"))?;
                owned.push_str(name);
                Some(ReplicaInventoryKey::Reference(owned))
            }
            (3, 16) => Some(ReplicaInventoryKey::Transaction(TransactionId::from_bytes(
                key.try_into().expect("checked key"),
            ))),
            (4, 16) if flags == 3 => Some(ReplicaInventoryKey::RefEvent(
                TransactionId::from_bytes(key.try_into().expect("checked key")),
            )),
            _ => {
                return Err(Error::Integrity(
                    "inventory checkpoint key kind or width".into(),
                ));
            }
        };
        Ok(Self {
            project: ProjectId::from_bytes(bytes[8..24].try_into().expect("fixed field")),
            replica: NodeId::from_bytes(bytes[24..40].try_into().expect("fixed field")),
            commitment: ContentId::from_bytes(bytes[40..72].try_into().expect("fixed field")),
            dag: flags & 1 != 0,
            events: flags & 2 != 0,
            after,
        })
    }
}
impl PinnedReplicaInventory<'_> {
    /// Export bounded progress data. Protected replica labels are local storage
    /// context, not unclonable machine identities or authenticated peer names.
    pub fn checkpoint(
        &self,
        cursor: Option<&ReplicaInventoryCursor>,
    ) -> Result<ReplicaInventoryCheckpoint> {
        self.check_ready()?;
        let replica = self.summary.replica.ok_or_else(|| {
            Error::Invalid("persistent inventory resume requires protected replica context".into())
        })?;
        let after = if let Some(cursor) = cursor {
            if !Arc::ptr_eq(&self.association, &cursor.association) {
                return Err(Error::Invalid(
                    "inventory cursor belongs to another snapshot".into(),
                ));
            }
            if let Some(key) = &cursor.after {
                self.validate_key_membership(key)?;
            }
            cursor.after.clone()
        } else {
            None
        };
        self.check_ready()?;
        Ok(ReplicaInventoryCheckpoint {
            project: self.summary.project,
            replica,
            commitment: self.summary.commitment,
            dag: self.summary.supports_merge_dag,
            events: self.summary.supports_ref_events,
            after,
        })
    }
    /// Resume only against this owner's already completely verified native pin.
    /// A new handle must capture and verify again; changed context is refused.
    pub fn resume(
        &self,
        checkpoint: &ReplicaInventoryCheckpoint,
    ) -> Result<ReplicaInventoryCursor> {
        self.check_ready()?;
        if self.summary.project != checkpoint.project
            || self.summary.replica != Some(checkpoint.replica)
            || self.summary.commitment != checkpoint.commitment
            || self.summary.supports_merge_dag != checkpoint.dag
            || self.summary.supports_ref_events != checkpoint.events
        {
            return Err(Error::Invalid(
                "inventory checkpoint context changed".into(),
            ));
        }
        if let Some(key) = &checkpoint.after {
            self.validate_key_membership(key)?;
        }
        self.check_ready()?;
        Ok(self.new_cursor(checkpoint.after.clone()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample(after: Option<ReplicaInventoryKey>) -> ReplicaInventoryCheckpoint {
        ReplicaInventoryCheckpoint {
            project: ProjectId::from_bytes([1; 16]),
            replica: NodeId::from_bytes([2; 16]),
            commitment: ContentId::from_bytes([3; 32]),
            dag: true,
            events: true,
            after,
        }
    }
    #[test]
    fn checkpoint_roundtrip_preserves_every_canonical_navigation_key() {
        for key in [
            None,
            Some(ReplicaInventoryKey::Object(ContentId::from_bytes([5; 32]))),
            Some(ReplicaInventoryKey::Reference("main/sub".into())),
            Some(ReplicaInventoryKey::Transaction(TransactionId::from_bytes(
                [6; 16],
            ))),
            Some(ReplicaInventoryKey::RefEvent(TransactionId::from_bytes(
                [7; 16],
            ))),
        ] {
            let c = sample(key);
            let bytes = c.encode().unwrap();
            assert!(bytes.len() <= MAX_BYTES);
            let decoded = ReplicaInventoryCheckpoint::decode(&bytes).unwrap();
            assert_eq!(decoded.encode().unwrap(), bytes);
        }
    }
    #[test]
    fn checkpoint_refuses_truncation_future_profile_flags_and_hostile_widths() {
        let bytes = sample(Some(ReplicaInventoryKey::Reference("main".into())))
            .encode()
            .unwrap();
        for end in 0..bytes.len() {
            assert!(ReplicaInventoryCheckpoint::decode(&bytes[..end]).is_err());
        }
        for mode in 0..7 {
            let mut changed = bytes.clone();
            match mode {
                0 => changed[7] = b'2',
                1 => changed[72] = 2,
                2 => changed[72] = 4,
                3 => changed[73] = 255,
                4 => changed[74..76].copy_from_slice(&u16::MAX.to_be_bytes()),
                5 => changed.push(0),
                _ => changed[76] = 255,
            }
            assert!(ReplicaInventoryCheckpoint::decode(&changed).is_err());
        }
        assert!(
            sample(Some(ReplicaInventoryKey::Reference("../outside".into())))
                .encode()
                .is_err()
        );
    }
}
