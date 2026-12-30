// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use bimv_core::{Error, Result};
use serde::Serialize;
use std::{iter::Peekable, str::Chars};

const MAX_ROWS: usize = 500;
const MAX_COLUMNS: usize = 128;

#[derive(Serialize)]
struct Preview {
    headings: Vec<String>,
    rows: Vec<Vec<String>>,
    truncated: bool,
}

pub(super) fn document(text: &str, tab_separated: bool) -> Result<Vec<u8>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let delimiter = if tab_separated { '\t' } else { delimiter(text) };
    let mut input = text.chars().peekable();
    let headings = record(&mut input, delimiter)?.unwrap_or_default();
    let mut rows = Vec::new();
    while rows.len() < MAX_ROWS {
        let Some(row) = record(&mut input, delimiter)? else {
            break;
        };
        if row.len() != headings.len() {
            return Err(Error::Invalid(
                "Table preview requires a consistent column count.".into(),
            ));
        }
        rows.push(row);
    }
    let truncated = input.peek().is_some();
    serde_json::to_vec(&Preview {
        headings,
        rows,
        truncated,
    })
    .map_err(|_| Error::Invalid("Table preview encoding failed.".into()))
}

fn delimiter(text: &str) -> char {
    let mut quoted = false;
    let mut semicolon = false;
    for character in text.chars() {
        match character {
            '"' => quoted = !quoted,
            ',' if !quoted => return ',',
            ';' if !quoted => semicolon = true,
            '\r' | '\n' if !quoted => break,
            _ => {}
        }
    }
    if semicolon { ';' } else { ',' }
}

fn record(input: &mut Peekable<Chars<'_>>, delimiter: char) -> Result<Option<Vec<String>>> {
    if input.peek().is_none() {
        return Ok(None);
    }
    let invalid = || Error::Invalid("Malformed quoted table field.".into());
    let mut row = Vec::new();
    loop {
        if row.len() == MAX_COLUMNS {
            return Err(Error::Limit("table preview columns"));
        }
        let mut field = String::new();
        if input.next_if_eq(&'"').is_some() {
            loop {
                match input.next() {
                    Some('"') if input.next_if_eq(&'"').is_some() => field.push('"'),
                    Some('"') => break,
                    Some(character) => field.push(character),
                    None => return Err(invalid()),
                }
            }
        } else {
            while let Some(character) = input.next_if(|&c| c != delimiter && c != '\r' && c != '\n')
            {
                if character == '"' {
                    return Err(invalid());
                }
                field.push(character);
            }
        }
        row.push(field);
        match input.next() {
            Some(character) if character == delimiter => {}
            Some('\r') => {
                input.next_if_eq(&'\n');
                return Ok(Some(row));
            }
            Some('\n') | None => return Ok(Some(row)),
            Some(_) => return Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn previews_bom_semicolons_and_quoted_cells_without_interpreting_them() {
        let bytes = document(
            "\u{feff}Item;Quantity\r\n\"Wall; \"\"A\"\"\";12,5\r\n\"<script>\ntext\";=1+1",
            false,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            json!({
                "headings": ["Item", "Quantity"],
                "rows": [["Wall; \"A\"", "12,5"], ["<script>\ntext", "=1+1"]],
                "truncated": false,
            })
        );
    }

    #[test]
    fn rejects_ragged_or_malformed_rows_and_marks_the_row_limit() {
        assert!(document("a,b\n1\n", false).is_err());
        assert!(document("a,b\n\"one\"junk,2", false).is_err());
        let text = format!("a,b\n{}", "1,2\n".repeat(MAX_ROWS + 1));
        let value: serde_json::Value =
            serde_json::from_slice(&document(&text, false).unwrap()).unwrap();
        assert_eq!(value["rows"].as_array().unwrap().len(), MAX_ROWS);
        assert_eq!(value["truncated"], true);
    }
}
