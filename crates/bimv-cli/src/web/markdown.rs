// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert CommonMark to an allowlisted program of text and formatting nodes.
use bimv_core::{Error, Result};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::Serialize;

const MAX_EVENTS: usize = 16_384;
const MAX_DEPTH: usize = 128;

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Node<'a> {
    Open {
        tag: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        start: Option<u64>,
    },
    Close,
    Text {
        text: pulldown_cmark::CowStr<'a>,
    },
    Code {
        text: pulldown_cmark::CowStr<'a>,
    },
}

pub(super) fn document(text: &str) -> Result<Vec<u8>> {
    let mut nodes = Vec::new();
    let mut depth = 0;
    let mut table_header = false;
    for (count, event) in Parser::new_ext(text, Options::ENABLE_TABLES).enumerate() {
        if count == MAX_EVENTS {
            return Err(Error::Limit("Markdown preview events"));
        }
        let node = match event {
            Event::Start(tag) => {
                let end = tag.to_end();
                let Some(name) = tag_name(end, table_header) else {
                    continue;
                };
                if depth == MAX_DEPTH {
                    return Err(Error::Limit("Markdown preview nesting"));
                }
                depth += 1;
                if end == TagEnd::TableHead {
                    table_header = true;
                }
                let start = match tag {
                    Tag::List(start) => start,
                    _ => None,
                };
                Node::Open { tag: name, start }
            }
            Event::End(tag) => {
                if tag_name(tag, table_header).is_none() {
                    continue;
                }
                depth -= 1;
                if tag == TagEnd::TableHead {
                    table_header = false;
                }
                Node::Close
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => Node::Text { text },
            Event::Code(text) => Node::Code { text },
            Event::SoftBreak => Node::Text { text: "\n".into() },
            Event::HardBreak | Event::Rule => {
                nodes.push(Node::Open {
                    tag: if matches!(event, Event::Rule) {
                        "hr"
                    } else {
                        "br"
                    },
                    start: None,
                });
                Node::Close
            }
            _ => continue,
        };
        nodes.push(node);
    }
    serde_json::to_vec(&nodes).map_err(|error| Error::Invalid(error.to_string()))
}

fn tag_name(tag: TagEnd, table_header: bool) -> Option<&'static str> {
    Some(match tag {
        TagEnd::Paragraph => "p",
        TagEnd::Heading(level) => match level {
            HeadingLevel::H1 => "h1",
            HeadingLevel::H2 => "h2",
            HeadingLevel::H3 => "h3",
            HeadingLevel::H4 => "h4",
            HeadingLevel::H5 => "h5",
            HeadingLevel::H6 => "h6",
        },
        TagEnd::BlockQuote(_) => "blockquote",
        TagEnd::CodeBlock | TagEnd::HtmlBlock => "pre",
        TagEnd::List(false) => "ul",
        TagEnd::List(true) => "ol",
        TagEnd::Item => "li",
        TagEnd::Emphasis => "em",
        TagEnd::Strong => "strong",
        TagEnd::Table => "table",
        TagEnd::TableHead => "thead",
        TagEnd::TableRow => "tr",
        TagEnd::TableCell if table_header => "th",
        TagEnd::TableCell => "td",
        // Keep the text of links and images without handing any URL to the browser.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn markdown_table_has_header_and_body_cells() {
        let input = "| Item | Count |\n| --- | --- |\n| **Walls** | 4 |\n";
        let nodes: Vec<Value> = serde_json::from_slice(&document(input).unwrap()).unwrap();
        let tags: Vec<_> = nodes
            .iter()
            .filter_map(|node| node["tag"].as_str())
            .collect();
        assert_eq!(
            tags,
            ["table", "thead", "th", "th", "tr", "td", "strong", "td"]
        );
        assert_eq!(
            nodes.iter().filter(|node| node["op"] == "close").count(),
            tags.len()
        );
    }
}
