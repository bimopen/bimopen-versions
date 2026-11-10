// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multiple model synchronization rounds on one authenticated byte stream.

use super::{
    Completion, DeltaDownload, DeltaRequest, DeltaSource, DeltaSync, check_magic, complete_output,
    delta::serve_round, read_magic,
};
use crate::{
    ExchangeLimits,
    transfer::{Deadline, Limits},
};
use gitb_core::{Error, ProjectId, Result};
use std::{
    io::{Read, Write},
    time::Duration,
};

pub const MAX_SESSION_ROUNDS: u8 = 32;
pub(super) const OPEN: [u8; 8] = *b"GBXSES01";
const CLOSE: [u8; 8] = *b"GBXEND01";

pub(super) fn serve_session(
    mut input: impl Read,
    mut output: impl Write,
    source: &DeltaSource<'_>,
    limits: Limits,
    exchange: ExchangeLimits,
    deadline: Deadline,
) -> Result<()> {
    let mut request = [0];
    input.read_exact(&mut request)?;
    let [mut rounds] = request;
    if !(1..=MAX_SESSION_ROUNDS).contains(&rounds) {
        return Err(Error::Limit("delta session rounds"));
    }
    let millis = u32::try_from(deadline.remaining()?.as_millis()).unwrap_or(u32::MAX);
    if millis == 0 {
        return Err(Error::Limit("delta session duration"));
    }
    output.write_all(&OPEN)?;
    output.write_all(&millis.to_be_bytes())?;
    output.flush()?;
    loop {
        let magic = read_magic(&mut input)?;
        deadline.check()?;
        if magic == CLOSE {
            return complete_output(&mut output);
        }
        if rounds == 0 {
            return Err(Error::Limit("delta session rounds"));
        }
        rounds -= 1;
        serve_round(
            &mut input,
            &mut output,
            source,
            limits,
            exchange,
            deadline,
            magic,
        )?;
    }
}

/// A leased, serial session. Discard it after a failed or abandoned round.
pub struct DeltaSession<R, W> {
    input: R,
    output: W,
    rounds: u8,
    deadline: Deadline,
}

impl<R: Read, W: Write> DeltaSession<R, W> {
    pub fn connect(mut input: R, mut output: W, rounds: u8, limits: Limits) -> Result<Self> {
        if !(1..=MAX_SESSION_ROUNDS).contains(&rounds) {
            return Err(Error::Limit("delta session rounds"));
        }
        let setup = Deadline::new(limits.max_duration);
        setup.check()?;
        output.write_all(&OPEN)?;
        output.write_all(&[rounds])?;
        output.flush()?;
        check_magic(&mut input, OPEN)?;
        let mut millis = [0; 4];
        input.read_exact(&mut millis)?;
        let lease = Duration::from_millis(u64::from(u32::from_be_bytes(millis)));
        let remaining = lease
            .saturating_sub(setup.elapsed())
            .min(setup.remaining()?);
        if remaining.is_zero() {
            return Err(Error::Limit("delta session duration"));
        }
        Ok(Self {
            input,
            output,
            rounds,
            deadline: Deadline::new(remaining),
        })
    }

    pub fn lease_expired(&self) -> bool {
        self.deadline.check().is_err()
    }

    pub fn can_round_after(&self, delay: Duration) -> bool {
        self.rounds != 0
            && self
                .deadline
                .remaining()
                .is_ok_and(|remaining| remaining > delay)
    }

    fn next_round(&mut self, mut limits: Limits) -> Result<Limits> {
        limits.max_duration = limits.max_duration.min(self.deadline.remaining()?);
        self.rounds = self
            .rounds
            .checked_sub(1)
            .ok_or(Error::Limit("delta session rounds"))?;
        Ok(limits)
    }

    pub fn sync(
        &mut self,
        project: ProjectId,
        dag: bool,
        offer_limit: usize,
        limits: Limits,
    ) -> Result<DeltaSync<&mut R, &mut W>> {
        let limits = self.next_round(limits)?;
        DeltaSync::connect_inner(
            &mut self.input,
            &mut self.output,
            project,
            dag,
            offer_limit,
            limits,
            Completion::Round,
        )
    }

    pub fn fetch(
        &mut self,
        request: &DeltaRequest,
        limits: Limits,
    ) -> Result<DeltaDownload<&mut R, &mut W>> {
        let limits = self.next_round(limits)?;
        DeltaDownload::connect_inner(
            &mut self.input,
            &mut self.output,
            request,
            limits,
            Completion::Round,
        )
    }

    pub fn finish(mut self) -> Result<()> {
        self.deadline.check()?;
        self.output.write_all(&CLOSE)?;
        self.output.flush()?;
        drop(self.output);
        Completion::Stream.read(&mut self.input)?;
        self.deadline.check()
    }
}
