// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert CommonMark to an allowlisted program of text and formatting nodes.
use bimv_core::{Error, Result};
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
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
    for (count, event) in Parser::new(text).enumerate() {
        if count == MAX_EVENTS {
            return Err(Error::Limit("Markdown preview events"));
        }
        let node = match event {
            Event::Start(tag) => {
                let Some(name) = tag_name(tag.to_end()) else {
                    continue;
                };
                if depth == MAX_DEPTH {
                    return Err(Error::Limit("Markdown preview nesting"));
                }
                depth += 1;
                let start = match tag {
                    Tag::List(start) => start,
                    _ => None,
                };
                Node::Open { tag: name, start }
            }
            Event::End(tag) => {
                if tag_name(tag).is_none() {
                    continue;
                }
                depth -= 1;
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

fn tag_name(tag: TagEnd) -> Option<&'static str> {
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
        // Keep the text of links and images without handing any URL to the browser.
        _ => return None,
    })
}
