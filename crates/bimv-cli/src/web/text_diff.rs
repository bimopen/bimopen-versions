// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded line comparison for verified opaque document revisions.
use bimv_core::{Error, Result};
use serde::Serialize;

const MAX_LINES: usize = 4096;
const MAX_CELLS: usize = 1_000_000;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Same,
    Added,
    Removed,
}

#[derive(Serialize)]
struct Line<'a> {
    kind: Kind,
    before: Option<usize>,
    after: Option<usize>,
    text: &'a str,
}

#[derive(Serialize)]
struct Comparison<'a> {
    added: usize,
    removed: usize,
    lines: Vec<Line<'a>>,
}

pub(super) fn document(before: &str, after: &str) -> Result<Vec<u8>> {
    let a: Vec<_> = before.split_inclusive('\n').take(MAX_LINES + 1).collect();
    let b: Vec<_> = after.split_inclusive('\n').take(MAX_LINES + 1).collect();
    if a.len() > MAX_LINES || b.len() > MAX_LINES {
        return Err(Error::Limit("text comparison lines"));
    }
    let prefix = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a_end = a.len() - suffix;
    let b_end = b.len() - suffix;
    let width = b_end - prefix + 1;
    let height = a_end - prefix + 1;
    let cells = width * height;
    if cells > MAX_CELLS {
        return Err(Error::Limit("text comparison work"));
    }
    let mut scores = vec![0_u16; cells];
    for i in (0..height - 1).rev() {
        for j in (0..width - 1).rev() {
            scores[i * width + j] = if a[prefix + i] == b[prefix + j] {
                scores[(i + 1) * width + j + 1] + 1
            } else {
                scores[(i + 1) * width + j].max(scores[i * width + j + 1])
            };
        }
    }

    let mut lines = Vec::with_capacity(a.len() + b.len());
    let shared = |i, j, text| Line {
        kind: Kind::Same,
        before: Some(i + 1),
        after: Some(j + 1),
        text,
    };
    lines.extend(
        a[..prefix]
            .iter()
            .enumerate()
            .map(|(i, &text)| shared(i, i, text)),
    );
    let (mut i, mut j) = (prefix, prefix);
    let (mut added, mut removed) = (0, 0);
    while i < a_end || j < b_end {
        let row = (i - prefix) * width;
        let column = j - prefix;
        if i < a_end && j < b_end && a[i] == b[j] {
            lines.push(shared(i, j, a[i]));
            i += 1;
            j += 1;
        } else if i < a_end
            && (j == b_end || scores[row + width + column] >= scores[row + column + 1])
        {
            lines.push(Line {
                kind: Kind::Removed,
                before: Some(i + 1),
                after: None,
                text: a[i],
            });
            removed += 1;
            i += 1;
        } else {
            lines.push(Line {
                kind: Kind::Added,
                before: None,
                after: Some(j + 1),
                text: b[j],
            });
            added += 1;
            j += 1;
        }
    }
    lines.extend(
        a[a_end..]
            .iter()
            .enumerate()
            .map(|(offset, &text)| shared(a_end + offset, b_end + offset, text)),
    );
    serde_json::to_vec(&Comparison {
        added,
        removed,
        lines,
    })
    .map_err(|error| Error::Invalid(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aligns_insertions_and_preserves_a_missing_final_newline() {
        let result: serde_json::Value = serde_json::from_slice(
            &document(
                "first\nold\nshared\nlast",
                "first\nnew\nmore\nshared\nlast\n",
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["added"], 3);
        assert_eq!(result["removed"], 2);
        assert_eq!(
            result["lines"][0],
            json!({"kind":"same","before":1,"after":1,"text":"first\n"})
        );
        assert_eq!(
            result["lines"][4],
            json!({"kind":"same","before":3,"after":4,"text":"shared\n"})
        );
        assert_eq!(result["lines"][5]["text"], "last");
        assert_eq!(result["lines"][6]["text"], "last\n");
    }

    #[test]
    fn refuses_excessive_work_but_accepts_long_common_context() {
        assert!(matches!(
            document(&"a\n".repeat(1000), &"b\n".repeat(1000)),
            Err(Error::Limit(_))
        ));
        let common = "same\n".repeat(4095);
        assert!(document(&format!("{common}a"), &format!("{common}b")).is_ok());
    }
}
