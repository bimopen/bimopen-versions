// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{DraftReceipt, EditorClient, Error, Request, Result, RevertPlan, RevertSelection};
use bimv_core::{ContentId, TransactionId};
use serde::Deserialize;
use std::io::{Read, Write};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AppliedRevert {
    pub reverted: ContentId,
    pub receipt: DraftReceipt,
    pub edit_session_closed: bool,
    pub semantically_validated: bool,
}

impl<R: Read, W: Write> EditorClient<R, W> {
    /// Whether this connection supports reversible local history operations.
    pub fn local_revert_available(&self) -> bool {
        self.local_revert
    }

    /// Preview whole-record compensation at the specified retained head.
    pub fn preview_revert(&mut self, selection: RevertSelection) -> Result<RevertPlan> {
        if !self.local_revert_available() {
            return Err(Error::Input("editor local revert is unavailable"));
        }
        #[derive(Deserialize)]
        struct Reply {
            plan: RevertPlan,
        }
        let Reply { plan } = self.request(Request::RevertPreview { selection })?;
        if plan.selection != selection || plan.semantically_validated {
            return self.protocol_error("invalid local revert preview");
        }
        Ok(plan)
    }

    /// Append compensation to the configured branch at the exact expected head.
    /// After an uncertain response, retry with the same selection, transaction
    /// and message. A replay acknowledgement leaves the new edit session open.
    pub fn apply_revert(
        &mut self,
        selection: RevertSelection,
        transaction: TransactionId,
        message: &str,
        allow_unvalidated: bool,
    ) -> Result<AppliedRevert> {
        if !self.local_revert_available() {
            return Err(Error::Input("editor local revert is unavailable"));
        }
        if !allow_unvalidated {
            return Err(Error::Input(
                "revert requires explicit acceptance of an unvalidated result",
            ));
        }
        if self.pending.is_some() {
            return Err(Error::Input(
                "discard the prepared edit before applying revert",
            ));
        }
        let reply: AppliedRevert = self.request(Request::RevertApply {
            selection,
            transaction,
            message,
            allow_unvalidated,
        })?;
        if reply.reverted != selection.revision
            || reply.semantically_validated
            || reply.receipt.durability != "local-durable"
            || reply.receipt.attribution != "unattributed-draft"
            || (reply.receipt.replayed && reply.edit_session_closed)
        {
            return self.protocol_error("invalid local revert acknowledgement");
        }
        Ok(reply)
    }
}
