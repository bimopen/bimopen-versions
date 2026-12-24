// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reference discovery and explicit local branch operations.
use bimv_core::{BranchHead, BranchPage, ContentId, Error, Repository, Result};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Working,
    Received,
    Internal,
}

pub(super) fn kind(name: &str) -> Kind {
    match name.split('/').next() {
        Some("received") => Kind::Received,
        Some("exchange" | "review" | "workflow" | "rebase") => Kind::Internal,
        _ => Kind::Working,
    }
}

#[derive(Serialize)]
pub(super) struct Page {
    branches: Vec<Branch>,
    next_after: Option<String>,
}

#[derive(Serialize)]
struct Branch {
    #[serde(flatten)]
    head: BranchHead,
    kind: Kind,
}

impl From<BranchPage> for Page {
    fn from(page: BranchPage) -> Self {
        Self {
            next_after: page.next_after,
            branches: page
                .branches
                .into_iter()
                .map(|head| Branch {
                    kind: kind(&head.name),
                    head,
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Created {
    name: String,
    head: ContentId,
    created: bool,
}

pub(super) fn create(repo: &Repository, name: String, from: ContentId) -> Result<Created> {
    if kind(&name) != Kind::Working {
        return Err(Error::Invalid(
            "editor branch uses a reserved namespace".into(),
        ));
    }
    let capability = repo.local_draft_capabilities()?;
    let created =
        match repo.create_branch_in_local_draft_capabilities(&name, Some(from), capability) {
            Ok(()) => true,
            Err(Error::BranchExists(_)) if repo.head(&name)? == Some(from) => false,
            Err(error) => return Err(error),
        };
    Ok(Created {
        name,
        head: from,
        created,
    })
}

#[derive(Serialize)]
pub(super) struct Deleted {
    name: String,
    deleted: bool,
    history_retained: bool,
}

pub(super) fn delete_merged(
    repo: &Repository,
    name: String,
    expected_head: ContentId,
    target: &str,
    expected_target_head: ContentId,
) -> Result<Deleted> {
    repo.delete_merged_branch(
        &name,
        expected_head,
        target,
        expected_target_head,
        Default::default(),
    )?;
    Ok(Deleted {
        name,
        deleted: true,
        history_retained: true,
    })
}

pub(super) fn delete(
    repo: &Repository,
    name: String,
    expected_head: Option<ContentId>,
) -> Result<Deleted> {
    if kind(&name) != Kind::Working {
        return Err(Error::Invalid(
            "editor branch uses a reserved namespace".into(),
        ));
    }
    repo.delete_branch(&name, expected_head)?;
    Ok(Deleted {
        name,
        deleted: true,
        history_retained: true,
    })
}
