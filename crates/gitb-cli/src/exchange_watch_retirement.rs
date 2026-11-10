// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retirement of the exact cache transfer after native receipt verification.

use super::super::SyncPass;
use super::{DeltaSshArgs, Result};
use gitb_core::{ContentId, NodeId, ProjectId, Repository};
use gitb_exchange::transfer::{
    DiscoveryLimits, Limits, MaintenanceAction, MaintenanceLimits, MaintenancePhase,
    MaintenanceReport, MaintenanceRequest, MaintenanceStatus, ReceivedDeltaRetirement, maintenance,
    maintenance_status,
};
use std::{fs, io::ErrorKind};

#[derive(Clone, Copy)]
struct ReceivedTransfer {
    transfer: ContentId,
    project: ProjectId,
    head: ContentId,
    checksum: ContentId,
}

enum Pending {
    Fresh(ReceivedTransfer),
    Guarded(MaintenanceRequest),
}

pub(super) struct Retirement {
    limits: MaintenanceLimits,
    recovery_checked: bool,
    pending: Option<Pending>,
}

impl Retirement {
    pub(super) fn new(limits: MaintenanceLimits) -> Self {
        Self {
            limits,
            recovery_checked: false,
            pending: None,
        }
    }

    pub(super) fn queue(&mut self, pass: &SyncPass) {
        if let SyncPass::Received { transfer, delta } = pass {
            self.pending = Some(Pending::Fresh(ReceivedTransfer {
                transfer: transfer.transfer.transfer_id,
                project: delta.selection.project,
                head: delta.selection.head,
                checksum: delta.checksum,
            }));
        }
    }

    pub(super) fn pending_id(&self) -> Option<ContentId> {
        match self.pending.as_ref()? {
            Pending::Fresh(transfer) => Some(transfer.transfer),
            Pending::Guarded(request) => match request.action {
                MaintenanceAction::RetireReceivedDelta(selection) => Some(selection.transfer),
                _ => None,
            },
        }
    }

    fn observe(&self, args: &DeltaSshArgs, limits: Limits) -> Result<MaintenanceStatus> {
        Ok(maintenance_status(
            &args.cache,
            limits,
            DiscoveryLimits {
                max_control_bytes: self.limits.max_plan_bytes,
                ..Default::default()
            },
        )?)
    }

    fn recover(&mut self, args: &DeltaSshArgs, limits: Limits) -> Result<()> {
        match fs::symlink_metadata(&args.cache) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(metadata) if metadata.is_dir() && fs::read_dir(&args.cache)?.next().is_none() => {
                return Ok(());
            }
            Ok(_) => {}
        }
        let status = self.observe(args, limits)?;
        let pending = status.unpublished.or_else(|| {
            status
                .published
                .filter(|entry| entry.phase == MaintenancePhase::Pending)
        });
        if let Some(entry) = pending {
            checked_selection(&entry.request)?;
            self.pending = Some(Pending::Guarded(entry.request));
        }
        Ok(())
    }

    pub(super) fn run_pending(&mut self, args: &DeltaSshArgs) -> Result<Option<MaintenanceReport>> {
        let limits = args.transfer.limits(args.native.exchange());
        if !self.recovery_checked {
            self.recover(args, limits)?;
            self.recovery_checked = true;
        }
        let freshly_verified = if let Some(Pending::Fresh(received)) = self.pending {
            let replica = retained_replica(args, received.project, received.head)?;
            let status = self.observe(args, limits)?;
            if status.unpublished.is_some()
                || status
                    .published
                    .as_ref()
                    .is_some_and(|entry| entry.phase == MaintenancePhase::Pending)
            {
                return Err("cache has a separate pending maintenance operation".into());
            }
            let previous = status.published.map(|entry| entry.checkpoint);
            let selection = ReceivedDeltaRetirement {
                transfer: received.transfer,
                project: received.project,
                replica,
                head: received.head,
                checksum: received.checksum,
            };
            self.pending = Some(Pending::Guarded(MaintenanceRequest {
                operation: operation_id(selection, previous),
                expected_previous: previous,
                action: MaintenanceAction::RetireReceivedDelta(selection),
            }));
            true
        } else {
            false
        };
        let Some(Pending::Guarded(request)) = self.pending.as_ref() else {
            return Ok(None);
        };
        let selection = checked_selection(request)?;
        if !freshly_verified
            && retained_replica(args, selection.project, selection.head)? != selection.replica
        {
            return Err("cache retirement belongs to a different physical replica".into());
        }
        let report = maintenance(&args.cache, request, limits, self.limits)?;
        self.pending = None;
        Ok(Some(report))
    }
}

fn retained_replica(args: &DeltaSshArgs, project: ProjectId, head: ContentId) -> Result<NodeId> {
    let target = Repository::open(&args.target)?;
    if target.project() != project || target.first_received_delta(&[head])? != Some(head) {
        return Err("cache retirement requires the exact retained delta receipt".into());
    }
    Ok(target.physical_replica_id()?)
}

fn checked_selection(request: &MaintenanceRequest) -> Result<ReceivedDeltaRetirement> {
    let MaintenanceAction::RetireReceivedDelta(selection) = request.action else {
        return Err("cache has a separate pending maintenance operation".into());
    };
    if request.operation != operation_id(selection, request.expected_previous) {
        return Err("cache retirement operation does not match its guarded selection".into());
    }
    Ok(selection)
}

fn operation_id(selection: ReceivedDeltaRetirement, previous: Option<ContentId>) -> ContentId {
    let mut bytes = b"gitb/watch/retire-received-delta/v1\0".to_vec();
    bytes.extend_from_slice(selection.transfer.as_bytes());
    bytes.extend_from_slice(selection.project.as_bytes());
    bytes.extend_from_slice(selection.replica.as_bytes());
    bytes.extend_from_slice(selection.head.as_bytes());
    bytes.extend_from_slice(selection.checksum.as_bytes());
    if let Some(previous) = previous {
        bytes.extend_from_slice(previous.as_bytes());
    }
    ContentId::hash(&bytes)
}
