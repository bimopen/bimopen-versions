// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reference discovery and explicit local branch creation.
use gitb_core::{BranchHead, ContentId, Error, Repository, Result};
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

pub(super) fn list(repo: &Repository, after: Option<&str>, limit: u16) -> Result<Page> {
    let page = repo.branch_page(after, limit)?;
    Ok(Page {
        next_after: page.next_after,
        branches: page
            .branches
            .into_iter()
            .map(|head| Branch {
                kind: kind(&head.name),
                head,
            })
            .collect(),
    })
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
