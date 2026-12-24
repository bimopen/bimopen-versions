// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed result of applying one generic record-model workflow step.

use super::{WorkflowIntegrationReceipt, WorkflowReplayReceipt};
use crate::ContentId;

/// The workflow-specific atomic completion of one prepared model step.
///
/// Keep receipts inline: constructing this result follows durable acknowledgment
/// and must not introduce a heap allocation on the success path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum WorkflowStepCompletion {
    Integration(WorkflowIntegrationReceipt),
    LinearReplay(WorkflowReplayReceipt),
}

/// Receipt for the generic record merge and its typed workflow transition.
#[derive(Debug)]
pub struct WorkflowStepReceipt {
    pub choices: ContentId,
    pub completion: WorkflowStepCompletion,
}
