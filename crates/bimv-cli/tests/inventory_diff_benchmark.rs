// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Opt-in end-to-end benchmark through the actual CLI and stored snapshots.

#[path = "inventory_diff_benchmark/fixture.rs"]
mod fixture;

use bimv_core::ContentId;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn cli(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_bimv"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].take()
}

struct Comparison<'a> {
    repo: &'a Path,
    base: ContentId,
    head: ContentId,
    expected: usize,
}

impl Comparison<'_> {
    fn measure(&self, stream: bool) -> (Duration, String) {
        let start = Instant::now();
        let mut offset = 0;
        let mut pages = 0;
        let mut hash = Sha256::new();
        let mut previous = None;
        let mut finished = false;
        while !finished {
            let mut command = Command::new(env!("CARGO_BIN_EXE_bimv"));
            command.args(["inventory", "diff"]).arg(self.repo).args([
                "--base",
                &self.base.to_string(),
                "--head",
                &self.head.to_string(),
                "--offset",
                &offset.to_string(),
                "--limit",
                "50",
            ]);
            if stream {
                command.arg("--stream");
            }
            let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
            let prior = pages;
            for line in BufReader::new(child.stdout.take().unwrap()).lines() {
                assert!(!finished);
                let response: Value = serde_json::from_str(&line.unwrap()).unwrap();
                assert_eq!(response["ok"], true);
                let result = &response["result"];
                assert_eq!(result["base"], self.base.to_string());
                assert_eq!(result["head"], self.head.to_string());
                assert_eq!(result["total"], self.expected);
                assert_eq!(result["semantically_validated"], false);
                let rows = result["changes"].as_array().unwrap();
                assert_eq!(rows.len(), 50.min(self.expected - offset));
                for row in rows {
                    assert_eq!(row["kind"], "added");
                    assert!(row["before"].is_null());
                    let path: Vec<String> =
                        serde_json::from_value(row["after"]["path"].clone()).unwrap();
                    assert!(previous.as_ref().is_none_or(|old| old < &path));
                    previous = Some(path);
                }
                hash.update(serde_json::to_vec(result).unwrap());
                pages += 1;
                offset += rows.len();
                finished = result["next_offset"].is_null();
                assert_eq!(finished, offset == self.expected);
                if !finished {
                    assert_eq!(result["next_offset"], offset);
                }
            }
            assert!(child.wait().unwrap().success());
            assert!(pages > prior);
            if stream {
                assert!(finished);
            } else {
                assert_eq!(pages, prior + 1);
            }
        }
        assert_eq!(offset, self.expected);
        (start.elapsed(), hex::encode(hash.finalize()))
    }
}

#[test]
#[ignore = "release benchmark creating 100,000 synthetic inventory files"]
fn compare_inventory_page_delivery() {
    let scratch = tempfile::tempdir().unwrap();
    let repo = scratch.path().join("repo");
    let (initial, base, head) = fixture::build(&repo, scratch.path());
    let incremental = Comparison {
        repo: &repo,
        base,
        head,
        expected: 1000,
    };
    let (_, reference) = incremental.measure(false);
    assert_eq!(incremental.measure(true).1, reference);
    for trial in 0..5 {
        for stream in [trial % 2 == 0, trial % 2 != 0] {
            let (elapsed, hash) = incremental.measure(stream);
            assert_eq!(reference, hash);
            println!(
                "rows=1000 trial={} stream={stream} us={} digest={hash}",
                trial + 1,
                elapsed.as_micros()
            );
        }
    }
    let full = Comparison {
        repo: &repo,
        base: initial,
        head,
        expected: 100_000,
    };
    let (elapsed, hash) = full.measure(true);
    println!(
        "rows=100000 stream=true us={} digest={hash}",
        elapsed.as_micros()
    );
}
