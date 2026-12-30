// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

use bimv_core::{
    ContentId, ProjectId, Repository, TransactionId, adapter::opaque::DEFAULT_CHUNK_BYTES,
};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(args: &[&str]) -> Value {
    let output = cli(args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["ok"], true);
    value["result"].clone()
}

fn refuse(args: &[&str], message: &str) {
    let output = cli(args);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(message), "{error}");
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn tx(value: u8) -> String {
    TransactionId::from_bytes([value; 16]).to_string()
}

#[test]
fn binary_history_supports_retries_exact_restore_and_bounded_differences() {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repository");
    let input = directory.path().join("artifact.bin");
    let output = directory.path().join("restored.bin");
    let old_output = directory.path().join("original.bin");
    let empty_output = directory.path().join("empty.bin");
    let mut initial = vec![0x83; DEFAULT_CHUNK_BYTES + 3];
    initial[..3].copy_from_slice(&[0, 255, 1]);
    let updated = [0, 128, 0, 255];
    ok(&[
        "init",
        p(&repository),
        "--project",
        &ProjectId::from_bytes([8; 16]).to_string(),
    ]);

    fs::write(&input, &initial).unwrap();
    let first_tx = tx(1);
    let first_command = [
        "opaque",
        "save",
        p(&repository),
        p(&input),
        "--transaction",
        &first_tx,
    ];
    let first = ok(&first_command);
    let initial_revision = first["receipt"]["revision"].as_str().unwrap();
    // Profile-1 revision IDs under the BIMopen Versions format domains.
    assert_eq!(
        initial_revision,
        "f9118e270c2f0d91d2ac73baffd638e1f2e0d80ee72ce7bf8b066e9728eec32c"
    );
    assert_eq!(first["records"], 3);
    assert_eq!(first["semantically_validated"], false);
    assert_eq!(ok(&first_command)["receipt"]["replayed"], true);

    fs::write(&input, updated).unwrap();
    let update_tx = tx(2);
    let update_command = [
        "opaque",
        "save",
        p(&repository),
        p(&input),
        "--transaction",
        &update_tx,
        "--expected-head",
        initial_revision,
    ];
    let second = ok(&update_command);
    let latest = second["receipt"]["revision"].as_str().unwrap();
    assert_eq!(
        latest,
        "358414263efdd3922ef2f284cf6e2f788f08247a71518963dae0fd2d128d6b5e"
    );
    assert_eq!(second["file_bytes"], updated.len());

    let selected = ok(&["verify", p(&repository), "--revision", initial_revision]);
    assert_eq!(selected["scope"], "revision_closure");
    assert_eq!(selected["revision"], initial_revision);
    assert_eq!(selected["verification"]["revisions"], 1);
    assert_eq!(selected["verification"]["transactions"], 1);
    assert_eq!(selected["shared_admission"], false);
    assert_eq!(ok(&["verify", p(&repository)])["revisions"], 2);
    assert_eq!(ok(&["head", p(&repository)])["head"], latest);
    let absent = ContentId::from_bytes([110; 32]).to_string();
    refuse(&["verify", p(&repository), "--revision", &absent], &absent);

    let diff = ok(&[
        "opaque",
        "diff",
        p(&repository),
        initial_revision,
        latest,
        "--limit",
        "1",
    ]);
    assert_eq!(diff["changed_blocks"], 2);
    assert_eq!(diff["truncated"], true);
    assert_eq!(diff["blocks"].as_array().unwrap().len(), 1);
    assert_eq!(diff["blocks"][0]["offset"], 0);
    assert_eq!(
        diff["before"]["digest"],
        ContentId::hash(&initial).to_string()
    );
    assert_eq!(
        diff["after"]["digest"],
        ContentId::hash(&updated).to_string()
    );

    ok(&[
        "opaque",
        "export",
        p(&repository),
        initial_revision,
        p(&old_output),
    ]);
    ok(&["opaque", "export", p(&repository), latest, p(&output)]);
    assert_eq!(fs::read(&old_output).unwrap(), initial);
    assert_eq!(fs::read(&output).unwrap(), updated);
    let no_overwrite = cli(&[
        "opaque",
        "export",
        p(&repository),
        initial_revision,
        p(&output),
    ]);
    assert!(!no_overwrite.status.success());
    assert_eq!(fs::read(&output).unwrap(), updated);
    refuse(
        &[
            "opaque",
            "save",
            p(&repository),
            p(&input),
            "--transaction",
            &tx(9),
            "--expected-head",
            latest,
        ],
        "opaque file matches the selected revision",
    );
    refuse(
        &[
            "opaque",
            "save",
            p(&repository),
            p(&input),
            "--transaction",
            &tx(10),
            "--expected-head",
            initial_revision,
        ],
        "head changed",
    );

    let empty_input = directory.path().join("empty-input.bin");
    fs::write(&empty_input, []).unwrap();
    let third = ok(&[
        "opaque",
        "save",
        p(&repository),
        p(&empty_input),
        "--transaction",
        &tx(3),
        "--expected-head",
        latest,
    ]);
    let empty = third["receipt"]["revision"].as_str().unwrap();
    ok(&["opaque", "export", p(&repository), empty, p(&empty_output)]);
    assert!(fs::read(empty_output).unwrap().is_empty());
    let retry = ok(&update_command);
    assert_eq!(retry["receipt"]["revision"], latest);
    assert_eq!(retry["receipt"]["replayed"], true);
    assert_eq!(ok(&["head", p(&repository)])["head"], empty);
    assert_eq!(ok(&["verify", p(&repository)])["revisions"], 3);
}

#[test]
fn size_refusal_preserves_the_empty_branch() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("repository");
    drop(Repository::create(&path, ProjectId::from_bytes([9; 16])).unwrap());
    let input = directory.path().join("oversized.bin");
    fs::File::create(&input).unwrap().set_len(1025).unwrap();
    refuse(
        &[
            "opaque",
            "save",
            p(&path),
            p(&input),
            "--transaction",
            &tx(1),
            "--max-file-bytes",
            "1024",
        ],
        "opaque save file bytes",
    );
    assert!(ok(&["head", p(&path)])["head"].is_null());
}

#[test]
fn staged_save_updates_and_restores_a_file_beyond_the_legacy_limit() {
    use std::io::{Seek, SeekFrom, Write};

    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repository");
    drop(Repository::create(&repository, ProjectId::from_bytes([10; 16])).unwrap());
    let input = directory.path().join("large.bin");
    let output = directory.path().join("restored.bin");
    let mut file = fs::File::create(&input).unwrap();
    for block in 0..65u8 {
        file.write_all(&vec![block; DEFAULT_CHUNK_BYTES]).unwrap();
    }
    file.sync_all().unwrap();
    let save = ["opaque", "save", p(&repository), p(&input), "--transaction"];
    let first = ok(&[save.as_slice(), &[&tx(1)]].concat());
    let base = first["receipt"]["revision"].as_str().unwrap();
    let offset = DEFAULT_CHUNK_BYTES as u64 * 32;
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(b"one block changed").unwrap();
    file.sync_all().unwrap();
    drop(file);

    let update_tx = tx(2);
    let update = [save.as_slice(), &[&update_tx, "--expected-head", base]].concat();
    let second = ok(&update);
    let head = second["receipt"]["revision"].as_str().unwrap();
    assert_eq!(second["file_bytes"], 65 * DEFAULT_CHUNK_BYTES);
    assert_eq!(ok(&update)["receipt"]["replayed"], true);
    let diff = ok(&["opaque", "diff", p(&repository), base, head]);
    assert_eq!(diff["changed_blocks"], 1);
    assert_eq!(diff["blocks"][0]["offset"], offset);
    ok(&["opaque", "export", p(&repository), head, p(&output)]);
    assert_eq!(fs::read(output).unwrap(), fs::read(input).unwrap());
}
