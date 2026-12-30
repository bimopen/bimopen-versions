// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;
use bimv_core::{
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
    Command::new(env!("CARGO_BIN_EXE_bimv"))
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
fn refuse(args: &[&str], reason: &str) -> Value {
    let output = call(args);
    assert!(
        !output.status.success(),
        "unexpected success for {args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
    serde_json::from_slice(&output.stderr).unwrap()
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn local_review_list_is_bounded_and_reports_status_and_head_freshness() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("model");
    let repo = Repository::create(&path, ProjectId::from_bytes([11; 16])).unwrap();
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
    drop(repo);

    let empty = success(&["review", "list", p(&path)]);
    assert!(
        empty["local_review"]["reviews"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(empty["local_review"]["next_after"].is_null());

    let first = tx(4).to_string();
    let second = tx(5).to_string();
    let source_id = source.to_string();
    let base_id = base.to_string();
    let path_arg = p(&path);
    for review in [&first, &second] {
        success(&[
            "review",
            "open",
            path_arg,
            "--source-branch",
            "feature",
            "--source",
            &source_id,
            "--destination-branch",
            "main",
            "--destination",
            &base_id,
            "--base",
            &base_id,
            "--transaction",
            review,
            "--title",
            "Structural review",
        ]);
    }

    let first_page = success(&["review", "list", p(&path), "--limit", "1"]);
    assert_eq!(
        first_page["local_review"]["reviews"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(first_page["local_review"]["reviews"][0]["review"], first);
    assert_eq!(
        first_page["local_review"]["reviews"][0]["title"],
        "Structural review"
    );
    assert_eq!(first_page["local_review"]["reviews"][0]["status"], "open");
    assert!(
        first_page["local_review"]["reviews"][0]["heads_match_proposal"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(first_page["local_review"]["next_after"], first);

    let second_page = success(&[
        "review",
        "list",
        p(&path),
        "--after",
        &first,
        "--limit",
        "1",
    ]);
    assert_eq!(second_page["local_review"]["reviews"][0]["review"], second);
    assert!(second_page["local_review"]["next_after"].is_null());

    let repo = Repository::open(&path).unwrap();
    let changed_destination = commit(
        &repo,
        "main",
        Some(base),
        6,
        2,
        None,
        Some(b"destination changed"),
    );
    drop(repo);
    let stale = success(&["review", "list", p(&path), "--limit", "1"]);
    assert!(
        !stale["local_review"]["reviews"][0]["heads_match_proposal"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        stale["local_review"]["reviews"][0]["observed_destination"],
        changed_destination.to_string()
    );

    let first_head = stale["local_review"]["reviews"][0]["head"]
        .as_str()
        .unwrap()
        .to_owned();
    success(&[
        "review",
        "close",
        p(&path),
        &first,
        "--expected-head",
        &first_head,
        "--transaction",
        &tx(7).to_string(),
        "--reason",
        "Completed",
    ]);
    let closed = success(&["review", "list", p(&path), "--limit", "1"]);
    assert_eq!(closed["local_review"]["reviews"][0]["status"], "closed");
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
    let witness = path.join(".bimv-storage/witness.json");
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
    let witness = path.join(".bimv-storage/witness.json");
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
    use bimv_core::{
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
    let publisher_id = UserId::from_bytes([29; 16]);
    let mut publisher = MemorySigner::from_seed([30; 32]);
    let alternate_user = UserId::from_bytes([38; 16]);
    let mut alternate_reviewer = MemorySigner::from_seed([39; 32]);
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
    apply_control(
        &repo,
        &mut policy,
        ControlChange::Enroll {
            subject: Subject::User(publisher_id),
            public_key: publisher.public_key(),
            permissions: vec![Permission::Publish],
        },
    );
    apply_control(
        &repo,
        &mut policy,
        ControlChange::Enroll {
            subject: Subject::User(alternate_user),
            public_key: alternate_reviewer.public_key(),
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
    let witness = path.join(".bimv-storage/witness.json");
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

    let mut alternate_body = signed.body.clone();
    let alternate_id = ActionId::from_bytes([40; 16]);
    alternate_body.id = alternate_id;
    alternate_body.actor = Subject::User(alternate_user);
    alternate_body.credential = alternate_reviewer.public_key().credential_id();
    let alternate_digest = alternate_body.digest().unwrap();
    let alternate = sign_action(
        alternate_body,
        &mut alternate_reviewer,
        SigningIntent::ExplicitConfirmation {
            body_digest: alternate_digest,
        },
    )
    .unwrap();
    let alternate_file = temp.path().join("alternate-approval.json");
    fs::write(&alternate_file, serde_json::to_vec(&alternate).unwrap()).unwrap();
    let mut retain_alternate = retain;
    *retain_alternate.last_mut().unwrap() = p(&alternate_file);
    success(&retain_alternate);
    let floor = fs::read(&witness).unwrap();

    let publication_action = ActionId::from_bytes([35; 16]).to_string();
    let publisher_text = publisher_id.to_string();
    let publisher_credential = publisher.public_key().credential_id().to_string();
    let node = NodeId::from_bytes([36; 16]).to_string();
    let session = SessionId::from_bytes([37; 16]).to_string();
    let approval_action = action_id.to_string();
    let publication_args = [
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
        "--approval",
        &approval_action,
    ];
    let prepare_publication = [
        ["review", "prepare-publication"].as_slice(),
        publication_args.as_slice(),
        &[
            "--action",
            &publication_action,
            "--user",
            &publisher_text,
            "--credential",
            &publisher_credential,
            "--node",
            &node,
            "--session",
            &session,
        ],
    ]
    .concat();
    let manifest = success(&prepare_publication);
    assert_eq!(manifest["approval_set_verified"], true);
    assert_eq!(manifest["publisher_identity_verified"], false);
    assert_eq!(
        manifest["local_review"]["evidence"]["approvals"][0]["reviewer"]["action"],
        approval_action
    );
    let publish_body: ActionBody =
        serde_json::from_value(manifest["local_review"]["body"].clone()).unwrap();
    assert_eq!(
        manifest["local_review"]["confirmation"],
        publish_body.digest().unwrap().to_string()
    );
    let sign = |body: ActionBody, signer: &mut MemorySigner| {
        let body_digest = body.digest().unwrap();
        sign_action(
            body,
            signer,
            SigningIntent::ExplicitConfirmation { body_digest },
        )
        .unwrap()
    };
    let signed_publication = sign(publish_body.clone(), &mut publisher);
    let publish_file = temp.path().join("publication.json");
    let inspect = [
        ["review", "inspect-publication"].as_slice(),
        publication_args.as_slice(),
        &["--action", p(&publish_file)],
    ]
    .concat();
    fs::write(
        &publish_file,
        serde_json::to_vec(&signed_publication).unwrap(),
    )
    .unwrap();
    let inspected = success(&inspect);
    assert_eq!(inspected["publisher_identity_verified"], true);
    assert_eq!(inspected["model_ref_published"], false);
    assert_eq!(
        inspected["local_review"]["publisher"]["actor"],
        json!({"kind":"user","id":publisher_id})
    );
    let alternate_id = alternate_id.to_string();
    let changed_set = [inspect.as_slice(), &["--approval", &alternate_id]].concat();
    refuse(&changed_set, "does not match the exact candidate");
    let pair = [
        prepare_publication.as_slice(),
        &["--approval", &alternate_id],
    ]
    .concat();
    let forward = success(&pair);
    let mut reverse = pair;
    let first_approval = reverse.iter().position(|arg| *arg == "--approval").unwrap() + 1;
    let second_approval = reverse.len() - 1;
    reverse.swap(first_approval, second_approval);
    assert_eq!(
        forward["local_review"]["confirmation"],
        success(&reverse)["local_review"]["confirmation"]
    );
    let duplicate_approvals = [inspect.as_slice(), &["--approval", &approval_action]].concat();
    refuse(&duplicate_approvals, "approval identifiers must be unique");

    let mut wrong_publisher = publish_body.clone();
    wrong_publisher.actor = Subject::User(user_id);
    wrong_publisher.credential = credential;
    let wrong_publisher = sign(wrong_publisher, &mut reviewer);
    fs::write(&publish_file, serde_json::to_vec(&wrong_publisher).unwrap()).unwrap();
    refuse(&inspect, "permission");
    let mut wrong_context = publish_body;
    let bimv_core::identity::action::Operation::Publish { manifest_root, .. } =
        &mut wrong_context.operation
    else {
        panic!("expected a publication operation");
    };
    *manifest_root = ContentId::hash(b"Different publication manifest");
    let wrong_context = sign(wrong_context, &mut publisher);
    fs::write(&publish_file, serde_json::to_vec(&wrong_context).unwrap()).unwrap();
    refuse(&inspect, "does not match the exact candidate");
    fs::write(
        &publish_file,
        serde_json::to_vec(&signed_publication).unwrap(),
    )
    .unwrap();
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
    refuse(&inspect, "publication policy head changed");
    let mut revoked_publication = inspect;
    let policy_position = revoked_publication
        .iter()
        .position(|arg| *arg == "--expected-policy")
        .unwrap()
        + 1;
    revoked_publication[policy_position] = &revoked_head;
    refuse(&revoked_publication, "publication evidence is ineligible");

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

#[test]
fn signed_comment_and_author_evidence_survive_revocation_and_restore() {
    use bimv_core::{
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
    let trust = temp.path().join("trust");
    let project = ProjectId::from_bytes([41; 16]);
    let domain = DomainId::from_bytes([42; 16]);
    let user = UserId::from_bytes([43; 16]);
    let mut signer = MemorySigner::from_seed([44; 32]);
    let importer = UserId::from_bytes([53; 16]);
    let mut importer_signer = MemorySigner::from_seed([54; 32]);
    let mut root = MemorySigner::from_seed([45; 32]);
    let credential = signer.public_key().credential_id();
    let anchor = TrustAnchor::new(project, domain, root.public_key());
    common::pin(&trust, std::slice::from_ref(&anchor));
    let repo = Repository::create(&path, project).unwrap();
    let base = commit(&repo, "main", None, 1, 1, None, Some(b"base"));
    repo.create_branch("feature", Some(base)).unwrap();
    let source = commit(
        &repo,
        "feature",
        Some(base),
        2,
        1,
        Some(b"base"),
        Some(b"new"),
    );
    let review = tx(3);
    let opening = repo
        .open_local_review(
            review,
            Proposal {
                source_branch: "feature".into(),
                source,
                destination_branch: "main".into(),
                destination: base,
                base,
                candidate: None,
                title: "Signed discussion".into(),
            },
            Default::default(),
        )
        .unwrap()
        .revision;
    let closed_seed = temp.path().join("closed-seed-backup");
    let closed_replica = temp.path().join("closed-replica");
    repo.export_backup(&closed_seed, Default::default())
        .unwrap();
    let (closed_repo, _) =
        Repository::restore_backup(&closed_seed, &closed_replica, None, Default::default())
            .unwrap();
    let closed_head = closed_repo
        .close_local_review(review, opening, tx(119), "Review completed".into())
        .unwrap()
        .revision;
    for replica in [&repo, &closed_repo] {
        replica.enable_authority_journal().unwrap();
        replica.register_authority(anchor.clone()).unwrap();
    }
    let mut policy = PolicyState::new(anchor.clone());
    let mut apply = |repo: &Repository, policy: &mut PolicyState, change: ControlChange| {
        let digest = policy
            .prepare_control(change.clone(), root.public_key().credential_id())
            .digest()
            .unwrap();
        let record = policy.create_control(change, &mut root, digest).unwrap();
        repo.append_control(&anchor, policy.head(), record.clone())
            .unwrap();
        policy.apply(record.clone()).unwrap();
        record
    };
    let first_enrollment = apply(
        &repo,
        &mut policy,
        ControlChange::Enroll {
            subject: Subject::User(user),
            public_key: signer.public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    let second_enrollment = apply(
        &repo,
        &mut policy,
        ControlChange::Enroll {
            subject: Subject::User(importer),
            public_key: importer_signer.public_key(),
            permissions: vec![Permission::Comment, Permission::Import],
        },
    );
    let initial_policy = PolicyState::new(anchor.clone()).head();
    closed_repo
        .append_control(&anchor, initial_policy, first_enrollment.clone())
        .unwrap();
    closed_repo
        .append_control(&anchor, first_enrollment.id().unwrap(), second_enrollment)
        .unwrap();
    let bindings = [
        ("main".into(), 46),
        ("feature".into(), 47),
        (format!("review/{review}"), 48),
    ]
    .map(|(name, mark)| BranchBinding {
        name,
        domain,
        branch: BranchId::from_bytes([mark; 16]),
    });
    repo.enable_signed_realization(&bindings).unwrap();
    closed_repo.enable_signed_realization(&bindings).unwrap();
    drop(closed_repo);
    drop(repo);

    let review = review.to_string();
    let opening = opening.to_string();
    let project_text = project.to_string();
    let domain_text = domain.to_string();
    let root_text = anchor.root().to_string();
    let policy_text = policy.head().to_string();
    let user_text = user.to_string();
    let importer_text = importer.to_string();
    let importer_credential_text = importer_signer.public_key().credential_id().to_string();
    let credential_text = credential.to_string();
    let node = NodeId::from_bytes([49; 16]).to_string();
    let session = SessionId::from_bytes([50; 16]).to_string();
    let comment_tx = tx(4).to_string();
    let action = ActionId::from_bytes([51; 16]);
    let action_text = action.to_string();
    let anchor_file = temp.path().join("comment-anchor.json");
    let original_anchor =
        json!({"kind":"property","revision":source,"element":element(1),"path":"width"});
    fs::write(&anchor_file, original_anchor.to_string()).unwrap();
    let prepare = [
        "review",
        "prepare-comment",
        p(&path),
        &review,
        "--expected-head",
        &opening,
        "--transaction",
        &comment_tx,
        "--text",
        "Check the opening width.",
        "--anchor",
        p(&anchor_file),
        "--domain",
        &domain_text,
        "--policy",
        &policy_text,
        "--action",
        &action_text,
        "--user",
        &user_text,
        "--credential",
        &credential_text,
        "--node",
        &node,
        "--session",
        &session,
    ];
    let sign = |args: &[&str], signer: &mut MemorySigner| {
        let preparation = success(args);
        let body: ActionBody =
            serde_json::from_value(preparation["local_review"]["body"].clone()).unwrap();
        let body_digest = body.digest().unwrap();
        assert_eq!(
            preparation["local_review"]["confirmation"],
            body_digest.to_string()
        );
        sign_action(
            body,
            signer,
            SigningIntent::ExplicitConfirmation { body_digest },
        )
        .unwrap()
    };
    let signed = sign(&prepare, &mut signer);
    let action_file = temp.path().join("signed-comment.json");
    fs::write(&action_file, serde_json::to_vec(&signed).unwrap()).unwrap();
    let trust_args = [
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trusted-root",
        &root_text,
        "--trust-store",
        p(&trust),
    ];
    let add = [
        ["review", "add-signed-comment"].as_slice(),
        &prepare[2..12],
        trust_args.as_slice(),
        &[
            "--expected-policy",
            &policy_text,
            "--action",
            p(&action_file),
        ],
    ]
    .concat();
    let witness = path.join(".bimv-storage/witness.json");
    let before = fs::read(&witness).unwrap();
    let mut changed = add.clone();
    changed[9] = "Changed text";
    refuse(&changed, "does not match its exact text");
    assert_eq!(fs::read(&witness).unwrap(), before);

    let base_backup = temp.path().join("before-comment");
    let replica = temp.path().join("replica");
    let late_replica = temp.path().join("late-replica");
    let recipient_trust = temp.path().join("recipient-trust");
    common::pin(&recipient_trust, std::slice::from_ref(&anchor));
    success(&["backup", p(&path), p(&base_backup)]);
    success(&["restore", p(&base_backup), p(&replica)]);
    success(&["restore", p(&base_backup), p(&late_replica)]);

    let saved = success(&add);
    assert_eq!(saved["verified_user_identity"], true);
    assert_eq!(saved["local_review"]["replayed"], false);
    let evidence = &saved["local_review"]["evidence"];
    let revision = evidence["revision"].as_str().unwrap();
    assert_eq!(evidence["author"], json!({"kind":"user","id":user}));
    let history = success(&["review", "history", p(&path), &review]);
    assert_eq!(
        history["local_review"]["events"][0]["event"]["kind"],
        "signed_comment"
    );
    assert_eq!(
        history["local_review"]["events"][0]["event"]["data"]["anchor"],
        original_anchor
    );
    let inspect = [
        ["review", "inspect-comment", p(&path), &review, revision].as_slice(),
        trust_args.as_slice(),
    ]
    .concat();
    assert_eq!(success(&inspect)["local_review"], *evidence);

    let packet = temp.path().join("comment-packet.json");
    let export = [
        [
            "review",
            "export-comment",
            p(&path),
            &review,
            revision,
            p(&packet),
        ]
        .as_slice(),
        trust_args.as_slice(),
    ]
    .concat();
    assert_eq!(success(&export)["local_review"], *evidence);
    refuse(&export, "already exists");
    let mut recipient_args = trust_args;
    *recipient_args.last_mut().unwrap() = p(&recipient_trust);
    let import = [
        ["review", "import-comment", p(&replica), p(&packet)].as_slice(),
        recipient_args.as_slice(),
    ]
    .concat();
    let replica_witness = replica.join(".bimv-storage/witness.json");
    let before_import = fs::read(&replica_witness).unwrap();
    let inspect_packet = [
        ["review", "inspect-comment-packet", p(&replica), p(&packet)].as_slice(),
        recipient_args.as_slice(),
    ]
    .concat();
    let observation = success(&inspect_packet);
    assert_eq!(observation["historical_author_verified"], true);
    assert_eq!(observation["packet_observation"]["parent_matches"], true);
    assert_eq!(
        observation["packet_observation"]["exact_receipt_retained"],
        false
    );
    assert_eq!(observation["packet_observation"]["revision"], revision);
    assert_eq!(
        observation["packet_observation"]["author"],
        evidence["author"]
    );
    assert_eq!(fs::read(&replica_witness).unwrap(), before_import);

    let mut forged: Value = serde_json::from_slice(&fs::read(&packet).unwrap()).unwrap();
    forged["revision"] = json!(ContentId::hash(b"Wrong comment revision"));
    let forged_file = temp.path().join("forged-packet.json");
    fs::write(&forged_file, forged.to_string()).unwrap();
    let mut forged_import = import.clone();
    forged_import[3] = p(&forged_file);
    refuse(
        &forged_import,
        "revision differs from reconstructed revision",
    );
    assert_eq!(fs::read(&replica_witness).unwrap(), before_import);

    let divergent = temp.path().join("divergent-replica");
    success(&["restore", p(&base_backup), p(&divergent)]);
    let divergent_tx = tx(115).to_string();
    let divergent_action = ActionId::from_bytes([116; 16]).to_string();
    let mut divergent_prepare = prepare;
    divergent_prepare[2] = p(&divergent);
    divergent_prepare[7] = &divergent_tx;
    divergent_prepare[9] = "Check the clearance.";
    divergent_prepare[17] = &divergent_action;
    divergent_prepare[19] = &importer_text;
    divergent_prepare[21] = &importer_credential_text;
    let divergent_signature = sign(&divergent_prepare, &mut importer_signer);
    let divergent_action_file = temp.path().join("divergent-action.json");
    fs::write(
        &divergent_action_file,
        serde_json::to_vec(&divergent_signature).unwrap(),
    )
    .unwrap();
    let divergent_add = [
        ["review", "add-signed-comment"].as_slice(),
        &divergent_prepare[2..12],
        recipient_args.as_slice(),
        &[
            "--expected-policy",
            &policy_text,
            "--action",
            p(&divergent_action_file),
        ],
    ]
    .concat();
    let divergent_saved = success(&divergent_add);
    let divergent_evidence = &divergent_saved["local_review"]["evidence"];
    assert_eq!(
        divergent_evidence["author"],
        json!({"kind":"user","id":importer})
    );
    assert_ne!(divergent_evidence["revision"], revision);

    let attachment_packet: bimv_core::review::SignedCommentPacket =
        serde_json::from_slice(&fs::read(&packet).unwrap()).unwrap();
    let divergent_head: ContentId =
        serde_json::from_value(divergent_evidence["revision"].clone()).unwrap();
    let divergent_repo = Repository::open(&divergent).unwrap();
    let attachment = divergent_repo
        .prepare_signed_comment_attachment(
            &anchor,
            Some(policy.head()),
            &attachment_packet,
            divergent_head,
            tx(117),
        )
        .unwrap();
    assert_eq!(attachment.policy, policy.head());
    assert_eq!(attachment.sources.len(), 2);
    assert!(attachment.sources.contains(&attachment_packet.revision));
    let bimv_core::identity::action::Operation::CommentAttachment(context) = attachment.operation
    else {
        panic!("expected a distinct attachment operation");
    };
    assert_eq!(context.observed_head, divergent_head);
    assert_eq!(context.opening.to_string(), opening);
    assert_eq!(
        divergent_repo
            .prepare_signed_comment_attachment(
                &anchor,
                Some(policy.head()),
                &attachment_packet,
                attachment_packet.request.input.expected_head,
                tx(117)
            )
            .unwrap_err()
            .code(),
        "head_changed"
    );
    drop(divergent_repo);
    let divergent_witness = divergent.join(".bimv-storage/witness.json");
    let before_divergent_inspection = fs::read(&divergent_witness).unwrap();
    let mut divergent_inspect = inspect_packet.clone();
    divergent_inspect[2] = p(&divergent);
    let observation = success(&divergent_inspect);
    assert_eq!(observation["packet_observation"]["observed_status"], "open");
    assert_eq!(
        observation["packet_observation"]["source_policy_decision"]["status"],
        "eligible"
    );
    assert_eq!(observation["historical_author_verified"], true);
    assert_eq!(observation["shared_admission"], false);
    assert_eq!(
        observation["packet_observation"]["author"],
        evidence["author"]
    );
    assert_eq!(
        observation["packet_observation"]["expected_parent"],
        opening
    );
    assert_eq!(observation["packet_observation"]["parent_matches"], false);
    assert_eq!(
        observation["packet_observation"]["exact_receipt_retained"],
        false
    );
    assert_eq!(
        observation["packet_observation"]["observed_head"],
        divergent_evidence["revision"]
    );
    let mut divergent_import = import.clone();
    divergent_import[2] = p(&divergent);
    let divergent_error = refuse(&divergent_import, "head changed");
    assert_eq!(divergent_error["code"], "storage_uncertain");
    assert_eq!(divergent_error["recovery_required"], true);
    assert_eq!(
        divergent_error["coordination"]["repository_error_code"],
        "head_changed"
    );
    assert_eq!(
        fs::read(&divergent_witness).unwrap(),
        before_divergent_inspection
    );

    let imported = success(&import);
    assert_eq!(imported["importer_attribution"], "unattributed-local");
    assert_eq!(imported["local_review"]["evidence"], *evidence);
    assert_eq!(imported["local_review"]["replayed"], false);
    let after_import = fs::read(&replica_witness).unwrap();
    assert_eq!(success(&import)["local_review"]["replayed"], true);
    assert_eq!(fs::read(&replica_witness).unwrap(), after_import);
    let observation = success(&inspect_packet);
    assert_eq!(observation["packet_observation"]["parent_matches"], false);
    assert_eq!(
        observation["packet_observation"]["exact_receipt_retained"],
        true
    );
    assert_eq!(observation["packet_observation"]["observed_head"], revision);
    assert_eq!(fs::read(&replica_witness).unwrap(), after_import);
    let remote_history = success(&["review", "history", p(&replica), &review]);
    assert_eq!(remote_history, history);

    let attribution_tx = tx(55).to_string();
    let importer_action = ActionId::from_bytes([56; 16]).to_string();
    let prepare_import = [
        "review",
        "prepare-comment-import",
        p(&late_replica),
        p(&packet),
        "--transaction",
        &attribution_tx,
        "--trust-store",
        p(&recipient_trust),
        "--project",
        &project_text,
        "--domain",
        &domain_text,
        "--trusted-root",
        &root_text,
        "--action",
        &importer_action,
        "--user",
        &importer_text,
        "--credential",
        &importer_credential_text,
        "--node",
        &node,
        "--session",
        &session,
    ];
    let before_prepare = fs::read(late_replica.join(".bimv-storage/witness.json")).unwrap();
    let unenrolled_trust = temp.path().join("unenrolled-recipient-trust");
    common::pin(&unenrolled_trust, &[]);
    let mut untrusted_preparation = prepare_import;
    untrusted_preparation[7] = p(&unenrolled_trust);
    refuse(&untrusted_preparation, "not been independently enrolled");
    let mut forged_preparation = prepare_import;
    forged_preparation[3] = p(&forged_file);
    refuse(
        &forged_preparation,
        "revision differs from reconstructed revision",
    );
    assert_eq!(
        fs::read(late_replica.join(".bimv-storage/witness.json")).unwrap(),
        before_prepare
    );
    let invalid_signature_file = temp.path().join("invalid-comment-signature.json");
    let mut invalid_signature: Value = serde_json::from_slice(&fs::read(&packet).unwrap()).unwrap();
    let signature = invalid_signature["request"]["action"]["signature"]
        .as_str()
        .unwrap();
    let first = if signature.starts_with('0') { '1' } else { '0' };
    invalid_signature["request"]["action"]["signature"] =
        json!(format!("{first}{}", &signature[1..]));
    fs::write(&invalid_signature_file, invalid_signature.to_string()).unwrap();
    let mut invalid_preparation = prepare_import;
    invalid_preparation[3] = p(&invalid_signature_file);
    refuse(&invalid_preparation, "signature");
    assert_eq!(
        fs::read(late_replica.join(".bimv-storage/witness.json")).unwrap(),
        before_prepare
    );
    let mut divergent_preparation = prepare_import;
    divergent_preparation[2] = p(&divergent);
    refuse(&divergent_preparation, "head changed");
    assert_eq!(
        fs::read(&divergent_witness).unwrap(),
        before_divergent_inspection
    );

    let mut exact_tip_preparation = prepare_import;
    exact_tip_preparation[2] = p(&replica);
    assert_eq!(success(&exact_tip_preparation), success(&prepare_import));
    assert_eq!(fs::read(&replica_witness).unwrap(), after_import);

    let import_preparation = success(&prepare_import);
    let importer_body: ActionBody =
        serde_json::from_value(import_preparation["local_review"]["body"].clone()).unwrap();
    let importer_digest = importer_body.digest().unwrap();
    assert_eq!(
        import_preparation["local_review"]["confirmation"],
        importer_digest.to_string()
    );
    let importer_signed = sign_action(
        importer_body,
        &mut importer_signer,
        SigningIntent::ExplicitConfirmation {
            body_digest: importer_digest,
        },
    )
    .unwrap();
    let divergent_backup = temp.path().join("divergent-backup");
    let attached_replica = temp.path().join("attached-replica");
    success(&["backup", p(&divergent), p(&divergent_backup)]);
    success(&["restore", p(&divergent_backup), p(&attached_replica)]);
    let attachment_trust = temp.path().join("attachment-trust");
    common::pin(&attachment_trust, std::slice::from_ref(&anchor));
    let mut attachment_args = recipient_args;
    *attachment_args.last_mut().unwrap() = p(&attachment_trust);
    let mut attachment_policy = policy.clone();
    let attached_repo = Repository::open(&attached_replica).unwrap();
    let new_user = UserId::from_bytes([61; 16]);
    let new_signer = MemorySigner::from_seed([62; 32]);
    apply(
        &attached_repo,
        &mut attachment_policy,
        ControlChange::Enroll {
            subject: Subject::User(new_user),
            public_key: new_signer.public_key(),
            permissions: vec![Permission::Comment],
        },
    );
    drop(attached_repo);
    assert_ne!(
        attachment_policy.head(),
        attachment_packet.request.expected_policy
    );
    let transfer_backup = temp.path().join("attachment-transfer-backup");
    let transfer_repo = temp.path().join("attachment-transfer-repo");
    success(&["backup", p(&attached_replica), p(&transfer_backup)]);
    success(&["restore", p(&transfer_backup), p(&transfer_repo)]);
    let sign_attachment =
        |repo: &Repository, head, transaction, mark, signer: &mut MemorySigner| {
            let prepared = repo
                .prepare_signed_comment_attachment(
                    &anchor,
                    Some(policy.head()),
                    &attachment_packet,
                    head,
                    transaction,
                )
                .unwrap();
            let mut body = importer_signed.body.clone();
            body.id = ActionId::from_bytes([mark; 16]);
            body.policy = prepared.policy;
            body.operation = prepared.operation;
            body.sources = prepared.sources;
            sign_action(
                body.clone(),
                signer,
                SigningIntent::ExplicitConfirmation {
                    body_digest: body.digest().unwrap(),
                },
            )
            .unwrap()
        };
    let attachment_tx = tx(117).to_string();
    let attachment_id = ActionId::from_bytes([117; 16]).to_string();
    let divergent_head_text = divergent_head.to_string();
    let prepare_attachment = [
        [
            "review",
            "prepare-comment-attachment",
            p(&attached_replica),
            p(&packet),
            "--expected-head",
            &divergent_head_text,
            "--transaction",
            &attachment_tx,
        ]
        .as_slice(),
        attachment_args.as_slice(),
        &[
            "--action",
            &attachment_id,
            "--user",
            &importer_text,
            "--credential",
            &importer_credential_text,
            "--node",
            &node,
            "--session",
            &session,
        ],
    ]
    .concat();
    let attacher = sign(&prepare_attachment, &mut importer_signer);
    assert_eq!(attacher.body.policy, attachment_policy.head());
    let attachment_file = temp.path().join("signed-attachment.json");
    fs::write(&attachment_file, serde_json::to_vec(&attacher).unwrap()).unwrap();
    let attach = [
        ["review", "attach-comment", p(&attached_replica), p(&packet)].as_slice(),
        attachment_args.as_slice(),
        &["--action", p(&attachment_file)],
    ]
    .concat();
    let closed_head = closed_head.to_string();
    let mut closed_preparation = prepare_attachment.clone();
    closed_preparation[2] = p(&closed_replica);
    closed_preparation[5] = &closed_head;
    let closed_trust_flag = closed_preparation
        .iter()
        .position(|arg| *arg == "--trust-store")
        .unwrap();
    closed_preparation[closed_trust_flag + 1] = p(&recipient_trust);
    let closed_witness = closed_replica.join(".bimv-storage/witness.json");
    let before_closed_inspection = fs::read(&closed_witness).unwrap();
    refuse(&closed_preparation, "review is already closed");
    let archived_packet = temp.path().join("closed-review-evidence.json");
    let archive = [
        [
            "review",
            "inspect-comment-packet",
            p(&closed_replica),
            p(&packet),
        ]
        .as_slice(),
        recipient_args.as_slice(),
        &["--output", p(&archived_packet)],
    ]
    .concat();
    let archived = success(&archive);
    assert_eq!(archived["historical_author_verified"], true);
    assert_eq!(archived["evidence_saved"], true);
    assert_eq!(archived["packet_observation"]["observed_status"], "closed");
    assert_eq!(
        fs::read(&archived_packet).unwrap(),
        fs::read(&packet).unwrap()
    );
    assert_eq!(fs::read(&closed_witness).unwrap(), before_closed_inspection);

    let attached = success(&attach);
    assert_eq!(attached["shared_admission"], false);
    let attached = &attached["local_review"];
    assert_eq!(attached["source_author"], json!({"kind":"user","id":user}));
    assert_eq!(attached["importer"], json!({"kind":"user","id":importer}));
    assert_eq!(attached["source_revision"], revision);
    assert_eq!(
        attached["applied_policy"],
        attachment_policy.head().to_string()
    );
    assert_eq!(attached["replayed"], false);
    let attached_revision: ContentId =
        serde_json::from_value(attached["revision"].clone()).unwrap();
    let attached_repo = Repository::open(&attached_replica).unwrap();
    assert_eq!(attached_repo.head("main").unwrap(), Some(base));
    assert_eq!(attached_repo.head("feature").unwrap(), Some(source));

    let repeat = sign_attachment(
        &attached_repo,
        attached_revision,
        tx(118),
        118,
        &mut importer_signer,
    );
    let duplicate = attached_repo
        .attach_signed_review_comment(&anchor, Some(policy.head()), &attachment_packet, &repeat)
        .unwrap_err();
    assert!(duplicate.to_string().contains("already in this discussion"));
    drop(attached_repo);
    let history = success(&["review", "history", p(&attached_replica), &review]);
    let events = history["local_review"]["events"].as_array().unwrap();
    assert_eq!(events[0]["event"]["kind"], "comment_attachment");
    assert_eq!(events[0]["event"]["data"]["packet"]["revision"], revision);
    assert_eq!(events[1]["revision"], divergent_evidence["revision"]);
    let attached_backup = temp.path().join("attached-backup");
    let attached_restored = temp.path().join("attached-restored");
    success(&["backup", p(&attached_replica), p(&attached_backup)]);
    success(&["restore", p(&attached_backup), p(&attached_restored)]);
    let restored_repository = Repository::open(&attached_restored).unwrap();
    apply(
        &restored_repository,
        &mut attachment_policy,
        ControlChange::Revoke { credential },
    );
    drop(restored_repository);
    let mut retry_attachment = attach;
    retry_attachment[2] = p(&attached_restored);
    let retry = success(&retry_attachment);
    assert_eq!(retry["local_review"]["replayed"], true);
    assert_eq!(
        retry["local_review"]["revision"],
        attached_revision.to_string()
    );
    assert_eq!(
        success(&["review", "history", p(&attached_restored), &review]),
        history
    );

    let attachment_revision_text = attached_revision.to_string();
    let exported_attachment = temp.path().join("restored-attachment-packet.json");
    let inspect_attachment = [
        [
            "review",
            "inspect-comment-attachment",
            p(&attached_restored),
            &review,
            &attachment_revision_text,
        ]
        .as_slice(),
        attachment_args.as_slice(),
        &["--output", p(&exported_attachment)],
    ]
    .concat();
    let restored_witness = attached_restored.join(".bimv-storage/witness.json");
    let before_attachment_inspection = fs::read(&restored_witness).unwrap();
    let inspected = success(&inspect_attachment);
    assert_eq!(inspected["historical_author_verified"], true);
    assert_eq!(inspected["historical_importer_verified"], true);
    assert_eq!(
        inspected["local_review"]["source_author"],
        attached["source_author"]
    );
    assert_eq!(inspected["local_review"]["importer"], attached["importer"]);
    assert_eq!(
        fs::read(&exported_attachment).unwrap(),
        fs::read(&packet).unwrap()
    );
    refuse(&inspect_attachment, "already exists");
    assert_eq!(
        fs::read(&restored_witness).unwrap(),
        before_attachment_inspection
    );

    let bundle_file = temp.path().join("signed-attachment-bundle.json");
    let mut export_bundle = inspect_attachment.clone();
    let output_flag = export_bundle.len() - 2;
    export_bundle[output_flag] = "--bundle-output";
    export_bundle[output_flag + 1] = p(&bundle_file);
    success(&export_bundle);
    refuse(&export_bundle, "already exists");

    let transfer_trust = temp.path().join("attachment-transfer-trust");
    common::pin(&transfer_trust, std::slice::from_ref(&anchor));
    let mut transfer_args = attachment_args;
    *transfer_args.last_mut().unwrap() = p(&transfer_trust);
    let transfer = [
        [
            "review",
            "attach-comment",
            p(&transfer_repo),
            p(&bundle_file),
        ]
        .as_slice(),
        transfer_args.as_slice(),
        &["--bundle"],
    ]
    .concat();
    let transferred = success(&transfer);
    assert_eq!(
        transferred["local_review"]["revision"],
        attachment_revision_text
    );
    let replayed = success(&transfer);
    assert_eq!(replayed["local_review"]["replayed"], true);
    assert_eq!(
        success(&["review", "history", p(&transfer_repo), &review]),
        history
    );

    let importer_file = temp.path().join("signed-importer-action.json");
    fs::write(
        &importer_file,
        serde_json::to_vec(&importer_signed).unwrap(),
    )
    .unwrap();
    let attributed_import = [
        [
            "review",
            "import-comment-attributed",
            p(&late_replica),
            p(&packet),
        ]
        .as_slice(),
        recipient_args.as_slice(),
        &["--action", p(&importer_file)],
    ]
    .concat();
    let late_witness = late_replica.join(".bimv-storage/witness.json");
    let before_attributed_import = fs::read(&late_witness).unwrap();
    let tampered_action_file = temp.path().join("tampered-importer-action.json");
    let mut tampered_action: Value =
        serde_json::from_slice(&fs::read(&importer_file).unwrap()).unwrap();
    let signature = tampered_action["signature"].as_str().unwrap();
    let first = if signature.starts_with('0') { '1' } else { '0' };
    tampered_action["signature"] = json!(format!("{first}{}", &signature[1..]));
    fs::write(&tampered_action_file, tampered_action.to_string()).unwrap();
    let mut tampered_import = attributed_import.clone();
    *tampered_import.last_mut().unwrap() = p(&tampered_action_file);
    refuse(&tampered_import, "signature");
    assert_eq!(fs::read(&late_witness).unwrap(), before_attributed_import);
    let imported_attributed = success(&attributed_import);
    assert_eq!(imported_attributed["importer_attribution"], "signed");
    assert_eq!(
        imported_attributed["local_review"]["evidence"]["revision"],
        revision
    );
    let attributed_history = success(&["review", "history", p(&late_replica), &review]);
    assert_eq!(
        attributed_history["local_review"]["events"][0]["event"]["kind"],
        "import_attribution"
    );
    assert_eq!(
        attributed_history["local_review"]["events"][0]["event"]["data"]["source_revision"],
        revision
    );
    assert_eq!(
        attributed_history["local_review"]["events"][0]["event"]["data"]["importer_action"],
        importer_action
    );
    assert_eq!(
        attributed_history["local_review"]["events"][0]["event"]["data"]["importer_content"],
        importer_signed.content_id().unwrap().to_string()
    );
    assert_eq!(
        attributed_history["local_review"]["events"][1]["revision"],
        revision
    );
    assert_eq!(
        attributed_history["local_review"]["events"][1]["event"],
        remote_history["local_review"]["events"][0]["event"]
    );
    let after_attributed_import = fs::read(&late_witness).unwrap();
    assert_eq!(
        success(&attributed_import)["local_review"]["replayed"],
        true
    );
    assert_eq!(fs::read(&late_witness).unwrap(), after_attributed_import);

    let next_tx = tx(5).to_string();
    let next_action = ActionId::from_bytes([52; 16]).to_string();
    let mut next_prepare = prepare;
    next_prepare[5] = revision;
    next_prepare[7] = &next_tx;
    next_prepare[17] = &next_action;
    let next = sign(&next_prepare, &mut signer);
    let next_file = temp.path().join("next-comment.json");
    fs::write(&next_file, serde_json::to_vec(&next).unwrap()).unwrap();
    let mut next_add = add.clone();
    next_add[5] = revision;
    next_add[7] = &next_tx;
    *next_add.last_mut().unwrap() = p(&next_file);
    let repo = Repository::open(&path).unwrap();
    assert_eq!(repo.head("main").unwrap(), Some(base));
    assert_eq!(repo.head("feature").unwrap(), Some(source));
    assert_eq!(repo.retained_action(domain, action).unwrap().action, signed);
    let prior_policy = policy.head();
    let revoke = apply(&repo, &mut policy, ControlChange::Revoke { credential });
    drop(repo);
    let after_revoke = fs::read(&witness).unwrap();
    refuse(&next_add, "comment policy head changed");
    let replay = success(&add);
    assert_eq!(replay["local_review"]["replayed"], true);
    assert_eq!(replay["local_review"]["evidence"]["revision"], revision);
    let historical = success(&inspect);
    assert_eq!(historical["verified_user_identity"], true);
    assert_eq!(
        historical["local_review"]["presented_policy_decision"]["status"],
        "denied"
    );
    assert_eq!(fs::read(&witness).unwrap(), after_revoke);

    let late = Repository::open(&late_replica).unwrap();
    assert_eq!(late.head("main").unwrap(), Some(base));
    assert_eq!(late.head("feature").unwrap(), Some(source));
    late.append_control(&anchor, prior_policy, revoke.clone())
        .unwrap();
    let replica_repository = Repository::open(&replica).unwrap();
    replica_repository
        .append_control(&anchor, prior_policy, revoke)
        .unwrap();
    drop(replica_repository);
    let revoked_tip_witness = fs::read(&replica_witness).unwrap();
    refuse(&exact_tip_preparation, "comment import policy head changed");
    assert_eq!(fs::read(&replica_witness).unwrap(), revoked_tip_witness);
    drop(late);
    let late_witness = late_replica.join(".bimv-storage/witness.json");
    let before_late_import = fs::read(&late_witness).unwrap();
    let mut late_import = import;
    late_import[2] = p(&late_replica);
    // The attributed import already retained this exact comment. Revocation
    // must not turn its immutable successful retry into a fresh admission.
    let replayed_late_import = success(&late_import);
    assert!(
        replayed_late_import["local_review"]["replayed"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(fs::read(&late_witness).unwrap(), before_late_import);
    let revoked_repository = Repository::open(&replica).unwrap();
    let denied = revoked_repository
        .prepare_signed_comment_attachment(
            &anchor,
            Some(policy.head()),
            &attachment_packet,
            attachment_packet.revision,
            tx(118),
        )
        .unwrap_err();
    assert!(denied.to_string().contains("ineligible"));
    drop(revoked_repository);
    let revoked_observation = success(&inspect_packet);
    assert_eq!(revoked_observation["historical_author_verified"], true);
    assert_eq!(
        revoked_observation["packet_observation"]["observed_policy"],
        policy.head().to_string()
    );
    assert_eq!(
        revoked_observation["packet_observation"]["source_policy_decision"]["status"],
        "denied"
    );
    assert_eq!(fs::read(&replica_witness).unwrap(), revoked_tip_witness);

    let store = bimv_trust::TrustStore::open_existing(&recipient_trust).unwrap();
    let trusted_head = store.pin(project, domain).unwrap().checkpoint().head;
    assert_eq!(trusted_head, policy.head());
    refuse(
        &divergent_preparation,
        "remembered policy checkpoint is absent from the verified history",
    );
    assert_eq!(
        store.pin(project, domain).unwrap().checkpoint().head,
        trusted_head
    );
    assert_eq!(
        fs::read(&divergent_witness).unwrap(),
        before_divergent_inspection
    );

    let backup = temp.path().join("backup");
    let restored = temp.path().join("restored");
    success(&["backup", p(&path), p(&backup)]);
    success(&["restore", p(&backup), p(&restored)]);
    let mut restored_inspection = inspect;
    restored_inspection[2] = p(&restored);
    assert_eq!(success(&restored_inspection), historical);
}
