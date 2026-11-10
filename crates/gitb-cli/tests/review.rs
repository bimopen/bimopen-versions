// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;
use gitb_core::{
    Change, CommitRequest, ContentId, ElementId, ProjectId, Repository, TransactionId,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn tx(byte: u8) -> TransactionId {
    TransactionId::from_bytes([byte; 16])
}
fn element(byte: u8) -> ElementId {
    ElementId::from_bytes([byte; 16])
}
fn commit(
    repo: &Repository,
    branch: &str,
    head: Option<ContentId>,
    transaction: u8,
    key: u8,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> ContentId {
    repo.commit(&CommitRequest {
        branch: branch.into(),
        expected_head: head,
        transaction: tx(transaction),
        changes: vec![Change {
            element: element(key),
            expected: before.map(Repository::blob_id),
            value: after.map(<[u8]>::to_vec),
        }],
        message: "Review fixture".into(),
    })
    .unwrap()
    .revision
}
fn call(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gitb"))
        .args(args)
        .output()
        .unwrap()
}
fn success(args: &[&str]) -> Value {
    let output = call(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}
fn refuse(args: &[&str], reason: &str) {
    let output = call(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn local_review_pins_model_context_and_retains_comments_after_later_edits() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model");
    let repo = Repository::create(&path, ProjectId::from_bytes([12; 16])).unwrap();
    let base = commit(&repo, "main", None, 1, 1, None, Some(b"base"));
    repo.create_branch("feature", Some(base)).unwrap();
    let source = commit(
        &repo,
        "feature",
        Some(base),
        2,
        1,
        Some(b"base"),
        Some(b"proposal"),
    );
    let destination = commit(&repo, "main", Some(base), 3, 2, None, Some(b"destination"));
    drop(repo);

    let review = tx(4).to_string();
    let source_id = source.to_string();
    let destination_id = destination.to_string();
    let base_id = base.to_string();
    let open = [
        "review",
        "open",
        p(&path),
        "--source-branch",
        "feature",
        "--source",
        &source_id,
        "--destination",
        &destination_id,
        "--base",
        &base_id,
        "--transaction",
        &review,
        "--title",
        "Review the design",
    ];
    let witness = path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let mut stale = open;
    stale[8] = &base_id;
    refuse(&stale, "head changed");
    let mut unrelated = open;
    unrelated[10] = &source_id;
    refuse(&unrelated, "not an ancestor of both");
    let invalid_candidate = [open.as_slice(), &["--candidate", &source_id]].concat();
    refuse(&invalid_candidate, "does not descend");
    assert_eq!(fs::read(&witness).unwrap(), before);

    let opened = success(&open);
    assert_eq!(opened["verified_user_identity"], false);
    assert_eq!(opened["approved"], false);
    assert_eq!(opened["shared_admission"], false);
    let opening = opened["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();
    let history = ["review", "history", p(&path), &review];
    let observed = success(&history);
    assert_eq!(observed["local_review"]["heads_match_proposal"], true);
    assert_eq!(observed["local_review"]["proposal"]["source"], source_id);
    assert_eq!(
        observed["local_review"]["proposal"]["destination"],
        destination_id
    );

    let anchor_file = temp.path().join("anchor.json");
    let comment_id = tx(5).to_string();
    let comment = [
        "review",
        "comment",
        p(&path),
        &review,
        "--expected-head",
        opening,
        "--transaction",
        &comment_id,
        "--anchor",
        p(&anchor_file),
        "--text",
        "Check the opening width.",
    ];
    let anchor = |record| {
        json!({
            "kind":"property","revision":source,"element":record,"path":"width"
        })
    };
    let before_comment = fs::read(&witness).unwrap();
    fs::write(&anchor_file, anchor(element(99)).to_string()).unwrap();
    refuse(&comment, "absent from its anchored revision");
    assert_eq!(fs::read(&witness).unwrap(), before_comment);
    let original_anchor = anchor(element(1));
    fs::write(&anchor_file, original_anchor.to_string()).unwrap();
    let appended = success(&comment);
    let comment_head = appended["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();

    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(destination));
    assert_eq!(repo.head("feature").unwrap(), Some(source));
    let advanced = commit(
        &repo,
        "feature",
        Some(source),
        6,
        1,
        Some(b"proposal"),
        None,
    );
    drop(repo);
    let floor = fs::read(&witness).unwrap();
    assert_eq!(success(&open)["local_review"]["receipt"]["replayed"], true);
    assert_eq!(
        success(&comment)["local_review"]["receipt"]["replayed"],
        true
    );
    let mut duplicate = comment;
    duplicate[11] = "Changed text";
    refuse(&duplicate, "transaction identifier was reused");
    assert_eq!(fs::read(&witness).unwrap(), floor);

    let first = success(&[history.as_slice(), &["--limit", "1"]].concat());
    let page = &first["local_review"];
    assert_eq!(page["observed_source"], advanced.to_string());
    assert_eq!(page["heads_match_proposal"], false);
    assert_eq!(page["proposal"]["source"], source_id);
    assert_eq!(page["events"][0]["revision"], comment_head);
    assert_eq!(
        page["events"][0]["event"]["data"]["anchor"],
        original_anchor
    );
    assert_eq!(page["next"], opening);
    let second = success(&[history.as_slice(), &["--start", opening, "--limit", "1"]].concat());
    assert_eq!(second["local_review"]["events"][0]["event"]["kind"], "open");
    assert_eq!(second["local_review"]["next"], Value::Null);

    let backup = temp.path().join("backup");
    let restored = temp.path().join("restored");
    success(&["backup", p(&path), p(&backup)]);
    success(&["restore", p(&backup), p(&restored)]);
    let after = success(&["review", "history", p(&restored), &review]);
    assert_eq!(
        after["local_review"]["events"][0]["event"]["data"]["anchor"],
        original_anchor
    );
    assert_eq!(after["local_review"]["proposal"], page["proposal"]);
    assert_eq!(after["local_review"]["head"], comment_head);
}

#[test]
fn replacement_is_atomic_and_both_terminal_states_keep_their_history() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model");
    let repo = Repository::create(&path, ProjectId::from_bytes([13; 16])).unwrap();
    let base = commit(&repo, "main", None, 1, 1, None, Some(b"base"));
    repo.create_branch("feature", Some(base)).unwrap();
    let source = commit(
        &repo,
        "feature",
        Some(base),
        2,
        1,
        Some(b"base"),
        Some(b"first"),
    );
    drop(repo);

    let review = tx(3).to_string();
    let comment_tx = tx(4).to_string();
    let replacement = tx(6).to_string();
    let supersede_tx = tx(7).to_string();
    let close_tx = tx(8).to_string();
    let base_id = base.to_string();
    let opened = success(&[
        "review",
        "open",
        p(&path),
        "--transaction",
        &review,
        "--source-branch",
        "feature",
        "--source",
        &source.to_string(),
        "--destination",
        &base_id,
        "--base",
        &base_id,
        "--title",
        "Original proposal",
    ]);
    let opening = opened["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();
    let comment = success(&[
        "review",
        "comment",
        p(&path),
        &review,
        "--expected-head",
        opening,
        "--transaction",
        &comment_tx,
        "--text",
        "Original comment",
    ]);
    let old_tip = comment["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();
    let repo = Repository::open(&path).unwrap();
    let revised = commit(
        &repo,
        "feature",
        Some(source),
        5,
        1,
        Some(b"first"),
        Some(b"second"),
    );
    drop(repo);
    let revised_id = revised.to_string();
    let supersede = [
        "review",
        "supersede",
        p(&path),
        &review,
        "--expected-head",
        old_tip,
        "--transaction",
        &supersede_tx,
        "--replacement",
        &replacement,
        "--reason",
        "Updated model",
        "--source-branch",
        "feature",
        "--source",
        &revised_id,
        "--destination",
        &base_id,
        "--base",
        &base_id,
        "--title",
        "Replacement proposal",
    ];
    let witness = path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let mut stale = supersede;
    stale[5] = opening;
    refuse(&stale, "head changed");
    let mut collision = supersede;
    collision[7] = &comment_tx;
    refuse(&collision, "transaction identifier was reused");
    refuse(
        &["review", "history", p(&path), &replacement],
        "branch does not exist",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);

    let linked = success(&supersede);
    let receipts = &linked["local_review"]["receipts"];
    let old_terminal = receipts["superseded"]["revision"].as_str().unwrap();
    let replacement_opening = receipts["replacement"]["revision"].as_str().unwrap();
    assert_eq!(receipts["superseded"]["replayed"], false);
    assert_eq!(receipts["replacement"]["replayed"], false);
    let history =
        |review: &str| success(&["review", "history", p(&path), review])["local_review"].clone();
    let old = history(&review);
    assert_eq!(old["status"], "superseded");
    assert_eq!(
        old["replacement"],
        json!({"review":replacement,"opening":replacement_opening})
    );
    assert_eq!(
        old["events"][1]["event"]["data"]["text"],
        "Original comment"
    );
    let new = history(&replacement);
    assert_eq!(new["status"], "open");
    assert_eq!(
        new["replaces"],
        json!({"review":review,"opening":opening,"head":old_tip})
    );
    assert_eq!(new["proposal"]["source"], revised_id);
    refuse(
        &[
            "review",
            "comment",
            p(&path),
            &review,
            "--expected-head",
            old_terminal,
            "--transaction",
            &close_tx,
            "--text",
            "Late comment",
        ],
        "closed or superseded",
    );

    let close = [
        "review",
        "close",
        p(&path),
        &replacement,
        "--expected-head",
        replacement_opening,
        "--transaction",
        &close_tx,
        "--reason",
        "Withdrawn",
    ];
    let closed = success(&close);
    let terminal = closed["local_review"]["receipt"]["revision"]
        .as_str()
        .unwrap();
    assert_eq!(history(&replacement)["status"], "closed");
    refuse(
        &[
            "review",
            "comment",
            p(&path),
            &replacement,
            "--expected-head",
            terminal,
            "--transaction",
            &tx(9).to_string(),
            "--text",
            "Late comment",
        ],
        "closed or superseded",
    );

    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(base));
    assert_eq!(repo.head("feature").unwrap(), Some(revised));
    commit(
        &repo,
        "feature",
        Some(revised),
        10,
        1,
        Some(b"second"),
        Some(b"later"),
    );
    drop(repo);
    let after = fs::read(&witness).unwrap();
    let retry = success(&supersede);
    assert_eq!(
        retry["local_review"]["receipts"]["superseded"]["replayed"],
        true
    );
    assert_eq!(
        retry["local_review"]["receipts"]["replacement"]["replayed"],
        true
    );
    assert_eq!(success(&close)["local_review"]["receipt"]["replayed"], true);
    assert_eq!(fs::read(&witness).unwrap(), after);

    let backup = temp.path().join("backup");
    let restored = temp.path().join("restored");
    success(&["backup", p(&path), p(&backup)]);
    success(&["restore", p(&backup), p(&restored)]);
    for (id, status) in [(&review, "superseded"), (&replacement, "closed")] {
        let original = history(id);
        let recovered = success(&["review", "history", p(&restored), id]);
        assert_eq!(recovered["local_review"], original);
        assert_eq!(original["status"], status);
    }
}

#[test]
fn signed_review_approval_binds_one_opening_and_obeys_revocation() {
    use gitb_core::{
        ActionId, BranchBinding, BranchId, DomainId, NodeId, SessionId, UserId,
        identity::{
            action::{ActionBody, SigningIntent, sign_action},
            crypto::{MemorySigner, Signer},
            policy::{ControlChange, Permission, PolicyState, Subject, TrustAnchor},
        },
        review::Proposal,
    };

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model");
    let project = ProjectId::from_bytes([21; 16]);
    let domain = DomainId::from_bytes([22; 16]);
    let user_id = UserId::from_bytes([23; 16]);
    let mut reviewer = MemorySigner::from_seed([24; 32]);
    let mut root = MemorySigner::from_seed([25; 32]);
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    let trust = temp.path().join("trust");
    common::pin(&trust, std::slice::from_ref(&anchor));
    let repo = Repository::create(&path, project).unwrap();
    let base = commit(&repo, "main", None, 1, 1, None, Some(b"base"));
    repo.create_branch("feature", Some(base)).unwrap();
    let candidate = commit(
        &repo,
        "feature",
        Some(base),
        2,
        1,
        Some(b"base"),
        Some(b"candidate"),
    );
    let review = tx(3);
    let other = tx(4);
    let proposal = Proposal {
        source_branch: "feature".into(),
        source: candidate,
        destination_branch: "main".into(),
        destination: base,
        base,
        candidate: Some(candidate),
        title: "Exact approval fixture".into(),
    };
    let first = repo
        .open_local_review(review, proposal.clone(), Default::default())
        .unwrap()
        .revision;
    let second = repo
        .open_local_review(other, proposal, Default::default())
        .unwrap()
        .revision;
    repo.enable_authority_journal().unwrap();
    repo.register_authority(anchor.clone()).unwrap();
    let mut policy = PolicyState::new(anchor.clone());
    let credential = reviewer.public_key().credential_id();
    let mut apply_control = |repo: &Repository, policy: &mut PolicyState, change: ControlChange| {
        let confirmation = policy
            .prepare_control(change.clone(), root.public_key().credential_id())
            .digest()
            .unwrap();
        let control = policy
            .create_control(change, &mut root, confirmation)
            .unwrap();
        repo.append_control(&anchor, policy.head(), control.clone())
            .unwrap();
        policy.apply(control).unwrap();
    };
    apply_control(
        &repo,
        &mut policy,
        ControlChange::Enroll {
            subject: Subject::User(user_id),
            public_key: reviewer.public_key(),
            permissions: vec![Permission::Approve],
        },
    );
    repo.enable_signed_realization(
        &[
            ("main".into(), 31),
            ("feature".into(), 32),
            (format!("review/{review}"), 33),
            (format!("review/{other}"), 34),
        ]
        .map(|(name, mark)| BranchBinding {
            name,
            branch: BranchId::from_bytes([mark; 16]),
            domain,
        }),
    )
    .unwrap();
    drop(repo);

    let first_review = review.to_string();
    let first_head = first.to_string();
    let validation_profile = ContentId::hash(b"Declared validation profile").to_string();
    let validation_report = ContentId::hash(b"Declared validation result").to_string();
    let policy_head = policy.head().to_string();
    let domain_text = domain.to_string();
    let action_id = ActionId::from_bytes([26; 16]);
    let prepared = success(&[
        "review",
        "prepare-approval",
        p(&path),
        &first_review,
        "--expected-head",
        &first_head,
        "--domain",
        &domain_text,
        "--validation-profile",
        &validation_profile,
        "--validation-report",
        &validation_report,
        "--policy",
        &policy_head,
        "--action",
        &action_id.to_string(),
        "--user",
        &user_id.to_string(),
        "--credential",
        &credential.to_string(),
        "--node",
        &NodeId::from_bytes([27; 16]).to_string(),
        "--session",
        &SessionId::from_bytes([28; 16]).to_string(),
    ]);
    assert_eq!(prepared["verified_user_identity"], false);
    let preparation = &prepared["local_review"]["preparation"];
    assert_eq!(
        preparation["context"]["candidate_revision"],
        candidate.to_string()
    );
    assert_eq!(
        preparation["context"]["source_branch"],
        BranchId::from_bytes([32; 16]).to_string()
    );
    assert_eq!(
        preparation["context"]["destination_branch"],
        BranchId::from_bytes([31; 16]).to_string()
    );
    let body: ActionBody =
        serde_json::from_value(prepared["local_review"]["body"].clone()).unwrap();
    let body_digest = body.digest().unwrap();
    assert_eq!(
        prepared["local_review"]["confirmation"],
        body_digest.to_string()
    );
    let signed = sign_action(
        body,
        &mut reviewer,
        SigningIntent::ExplicitConfirmation { body_digest },
    )
    .unwrap();
    let action_file = temp.path().join("approval.json");
    fs::write(&action_file, serde_json::to_vec(&signed).unwrap()).unwrap();
    let project_text = project.to_string();
    let trusted_root = anchor.root().to_string();
    let retain = [
        "review",
        "retain-approval",
        p(&path),
        &first_review,
        "--expected-head",
        &first_head,
        "--validation-profile",
        &validation_profile,
        "--validation-report",
        &validation_report,
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trusted-root",
        &trusted_root,
        "--trust-store",
        p(&trust),
        "--expected-policy",
        &policy_head,
        "--action",
        p(&action_file),
    ];
    let witness = path.join(".gitb-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let second_review = other.to_string();
    let second_head = second.to_string();
    let mut cross_review = retain;
    cross_review[3] = &second_review;
    cross_review[5] = &second_head;
    refuse(
        &cross_review,
        "approval candidate or validation context changed",
    );
    let wrong_report = ContentId::hash(b"Different validation result").to_string();
    let mut wrong_validation = retain;
    wrong_validation[9] = &wrong_report;
    refuse(
        &wrong_validation,
        "approval candidate or validation context changed",
    );
    assert_eq!(fs::read(&witness).unwrap(), before);

    let retained = success(&retain);
    assert_eq!(retained["verified_user_identity"], true);
    assert_eq!(retained["approval_evidence_verified"], true);
    assert_eq!(retained["model_ref_published"], false);
    assert_eq!(retained["shared_admission"], false);
    assert_eq!(
        retained["local_review"]["reviewer"]["credential"],
        credential.to_string()
    );
    assert_eq!(retained["local_review"]["presented_policy"], policy_head);
    let floor = fs::read(&witness).unwrap();
    assert_eq!(success(&retain)["local_review"]["replayed"], true);
    assert_eq!(fs::read(&witness).unwrap(), floor);

    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(base));
    assert_eq!(repo.head("feature").unwrap(), Some(candidate));
    assert_eq!(
        repo.retained_action(domain, action_id).unwrap().action,
        signed
    );
    apply_control(&repo, &mut policy, ControlChange::Revoke { credential });
    drop(repo);
    let after_revoke = fs::read(&witness).unwrap();
    refuse(&retain, "approval policy head changed");
    let revoked_head = policy.head().to_string();
    let mut revoked = retain;
    revoked[19] = &revoked_head;
    refuse(&revoked, "approval is ineligible under the observed policy");
    assert_eq!(fs::read(&witness).unwrap(), after_revoke);
    assert_eq!(
        Repository::open(&path)
            .unwrap()
            .retained_action(domain, action_id)
            .unwrap()
            .action,
        signed
    );
}
