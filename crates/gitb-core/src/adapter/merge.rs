// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conservative whole-record three-way decisions, independent of file formats.
//!
//! These are pure diagnostics, not checked model, identity or publication proof.
//! The caller establishes correspondence and supplies exact alternatives (or
//! independently verified commitments to them). Equality includes every part of
//! an alternative that matters to that adapter, not just its payload hash.
//! Adapters retain grouping, placement, framing and semantic validation rules.
//! No persisted plan/decision encoding or field-merge algorithm is introduced.

/// Explicit whole-record alternatives. Selecting an absent alternative deletes;
/// selecting a present empty value retains that value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Base,
    Ours,
    Theirs,
    Delete,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    ConcurrentAdd,
    EditDelete,
    EditEdit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision<T> {
    Selected(Option<T>),
    Conflict(Conflict),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionError {
    UnresolvedConflict,
    ChoiceForAutomaticRecord,
}

/// At most three alternative comparisons; no copying, hashing or allocation.
/// Pass references or small handles. The caller bounds equality work under its
/// model/operation limits before calling; this function does not meter a user
/// implementation of PartialEq or execute an adapter callback under a writer.
/// Concurrent additions always require an explicit choice, including identical
/// bytes: equality alone does not establish common birth or cross-file identity.
pub fn classify<T: PartialEq + Copy>(
    base: Option<T>,
    ours: Option<T>,
    theirs: Option<T>,
) -> Decision<T> {
    if base.is_none() && ours.is_some() && theirs.is_some() {
        return Decision::Conflict(Conflict::ConcurrentAdd);
    }
    if ours == theirs {
        return Decision::Selected(ours);
    }
    if ours == base {
        return Decision::Selected(theirs);
    }
    if theirs == base {
        return Decision::Selected(ours);
    }
    Decision::Conflict(if ours.is_none() || theirs.is_none() {
        Conflict::EditDelete
    } else {
        Conflict::EditEdit
    })
}

/// Select an already explicit alternative without validating its context.
/// This helper is also usable after an adapter privately checks a complete set
/// of resolutions. It does not establish that a choice is required or allowed,
/// and it cannot authorize publication.
pub fn choose<T>(base: Option<T>, ours: Option<T>, theirs: Option<T>, choice: Choice) -> Option<T> {
    match choice {
        Choice::Base => base,
        Choice::Ours => ours,
        Choice::Theirs => theirs,
        Choice::Delete => None,
    }
}

/// Reclassify exact inputs and require one choice only for a conflict. A choice
/// cannot silently replace automatic content, even when it names that content.
/// Edited records remain separately checked explicit adapter inputs; an absent
/// optional field proposal is never interpreted as an automatic resolution.
pub fn select<T: PartialEq + Copy>(
    base: Option<T>,
    ours: Option<T>,
    theirs: Option<T>,
    choice: Option<Choice>,
) -> std::result::Result<Option<T>, SelectionError> {
    match (classify(base, ours, theirs), choice) {
        (Decision::Selected(value), None) => Ok(value),
        (Decision::Selected(_), Some(_)) => Err(SelectionError::ChoiceForAutomaticRecord),
        (Decision::Conflict(_), None) => Err(SelectionError::UnresolvedConflict),
        (Decision::Conflict(_), Some(choice)) => Ok(choose(base, ours, theirs, choice)),
    }
}

#[cfg(test)]
mod tests;
