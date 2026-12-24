// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Observe one served branch before requesting a model delta.

use super::{
    Completion, DeltaDownload, DeltaRequest, DeltaSource, check_magic, complete_output,
    delta::{read_candidates, write_candidates},
    invalid, with_remaining,
};
use crate::{
    ExchangeLimits,
    transfer::{Deadline, Limits},
};
use bimv_core::{DeltaBaseOffer, MAX_DELTA_BASE_CANDIDATES, ProjectId, Repository, Result};
use std::io::{Read, Write};

pub(super) const REQUEST: [u8; 8] = *b"GBXSYN01";

fn read_identity(input: &mut impl Read) -> Result<(ProjectId, bool)> {
    let mut project = [0; 16];
    input.read_exact(&mut project)?;
    let mut dag = [0; 1];
    input.read_exact(&mut dag)?;
    let dag = match dag {
        [0] => false,
        [1] => true,
        _ => return Err(invalid("invalid synchronization graph capability")),
    };
    Ok((ProjectId::from_bytes(project), dag))
}

pub(super) fn serve_offer(
    input: &mut impl Read,
    output: &mut impl Write,
    source: &DeltaSource<'_>,
    exchange: ExchangeLimits,
    deadline: Deadline,
) -> Result<Option<DeltaRequest>> {
    let (project, recipient_dag) = read_identity(input)?;
    let mut maximum = [0; 2];
    input.read_exact(&mut maximum)?;
    let maximum = usize::from(u16::from_be_bytes(maximum));
    let mut native = exchange.maintenance;
    native.max_duration = deadline.remaining()?;
    let offer = Repository::read_only_delta_offer(
        source.path,
        source.branch,
        source.scope,
        project,
        recipient_dag,
        maximum,
        native,
    )?;
    output.write_all(offer.project.as_bytes())?;
    output.write_all(&[u8::from(offer.dag)])?;
    write_candidates(output, &offer.candidates)?;
    output.flush()?;
    let mut action = [0; 1];
    input.read_exact(&mut action)?;
    deadline.check()?;
    match action {
        [0] => {
            complete_output(output)?;
            Ok(None)
        }
        [1] => {
            check_magic(input, super::delta::REQUEST)?;
            let request = DeltaRequest::read_body(input)?;
            if request.offer.project != project
                || request.offer.dag != recipient_dag
                || request.head != Some(offer.candidates[0])
                || request.expected_manifest.is_some()
            {
                return Err(invalid("delta request differs from observed branch tip"));
            }
            Ok(Some(request))
        }
        _ => Err(invalid("unknown branch synchronization action")),
    }
}

/// One bounded observation on an authenticated caller-owned stream. The
/// observed revision IDs are hints until native intake verifies the closure.
pub struct DeltaSync<R, W> {
    input: R,
    output: W,
    offer: DeltaBaseOffer,
    recipient_dag: bool,
    limits: Limits,
    deadline: Deadline,
    completion: Completion,
}

impl<R: Read, W: Write> DeltaSync<R, W> {
    pub fn connect(
        input: R,
        output: W,
        project: ProjectId,
        recipient_dag: bool,
        maximum: usize,
        limits: Limits,
    ) -> Result<Self> {
        Self::connect_inner(
            input,
            output,
            project,
            recipient_dag,
            maximum,
            limits,
            Completion::Stream,
        )
    }

    pub(super) fn connect_inner(
        mut input: R,
        mut output: W,
        project: ProjectId,
        recipient_dag: bool,
        maximum: usize,
        limits: Limits,
        completion: Completion,
    ) -> Result<Self> {
        if !(1..=MAX_DELTA_BASE_CANDIDATES).contains(&maximum) {
            return Err(invalid("invalid synchronization ancestry limit"));
        }
        let deadline = Deadline::new(limits.max_duration);
        deadline.check()?;
        output.write_all(&REQUEST)?;
        output.write_all(project.as_bytes())?;
        output.write_all(&[u8::from(recipient_dag)])?;
        output.write_all(&(maximum as u16).to_be_bytes())?;
        output.flush()?;
        let (actual_project, dag) = read_identity(&mut input)?;
        if actual_project != project || dag && !recipient_dag {
            return Err(invalid(
                "unexpected synchronization project or graph capability",
            ));
        }
        let candidates = read_candidates(&mut input, maximum)?;
        deadline.check()?;
        Ok(Self {
            input,
            output,
            recipient_dag,
            limits,
            deadline,
            completion,
            offer: DeltaBaseOffer {
                version: 1,
                project,
                dag,
                candidates,
            },
        })
    }

    pub fn offer(&self) -> &DeltaBaseOffer {
        &self.offer
    }

    pub fn finish(mut self) -> Result<()> {
        self.deadline.check()?;
        self.output.write_all(&[0])?;
        self.output.flush()?;
        drop(self.output);
        self.completion.read(&mut self.input)?;
        self.deadline.check()
    }

    pub fn download(mut self, offer: DeltaBaseOffer) -> Result<DeltaDownload<R, W>> {
        if offer.project != self.offer.project || offer.dag != self.recipient_dag {
            return Err(invalid("local synchronization offer differs from session"));
        }
        self.deadline.check()?;
        self.output.write_all(&[1])?;
        let request = DeltaRequest {
            offer,
            head: Some(self.offer.candidates[0]),
            expected_manifest: None,
        };
        DeltaDownload::connect_inner(
            self.input,
            self.output,
            &request,
            with_remaining(self.limits, self.deadline)?,
            self.completion,
        )
    }
}
