//! Markdown as a flat list of blocks: SwiftUI draws styled text, but not
//! lists, code blocks or tables.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// A stretch of text in one style.
#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    /// Only `https`, `http` and `mailto` links: a thread's text can come
    /// from anywhere.
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Cell {
    pub spans: Vec<Span>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Row {
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Block {
    Text {
        spans: Vec<Span>,
        /// 1 to 6, or 0 for a paragraph.
        heading: u8,
        /// How deep in lists it is.
        indent: u8,
        /// "•", or an item's number, on an item's first block.
        marker: Option<String>,
        quote: bool,
    },
    Code {
        language: Option<String>,
        text: String,
        indent: u8,
    },
    Table {
        header: Row,
        rows: Vec<Row>,
    },
    Rule,
}

pub fn markdown(text: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut writer = Writer::default();
    for event in Parser::new_ext(text, options) {
        writer.event(event);
    }
    writer.end_text();
    writer.blocks
}

#[derive(Default)]
struct Writer {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    style: Span,
    heading: u8,
    /// The next number of each open list; `None` for bullets.
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    quotes: usize,
    code: Option<(Option<String>, String)>,
    table: Option<(Row, Vec<Row>)>,
    row: Vec<Cell>,
}

impl Writer {
    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code {
                Some((_, code)) => code.push_str(&text),
                None => self.push(&text),
            },
            Event::Code(text) => {
                self.style.code = true;
                self.push(&text);
                self.style.code = false;
            }
            // HTML is shown as it was written.
            Event::Html(text) | Event::InlineHtml(text) => self.push(&text),
            Event::SoftBreak => self.push(" "),
            Event::HardBreak => self.push("\n"),
            Event::Rule => {
                self.end_text();
                self.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                self.marker = Some(if done { "☑" } else { "☐" }.into());
            }
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.end_text(),
            Tag::Heading { level, .. } => {
                self.end_text();
                self.heading = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
            }
            Tag::BlockQuote(_) => {
                self.end_text();
                self.quotes += 1;
            }
            Tag::CodeBlock(kind) => {
                self.end_text();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split([' ', ','])
                        .next()
                        .filter(|language| !language.is_empty())
                        .map(str::to_string),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((language, String::new()));
            }
            Tag::List(first) => {
                self.end_text();
                self.lists.push(first);
            }
            Tag::Item => {
                self.end_text();
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        format!("{}.", *number - 1)
                    }
                    _ => "•".into(),
                });
            }
            Tag::Emphasis => self.style.italic = true,
            Tag::Strong => self.style.bold = true,
            Tag::Strikethrough => self.style.strike = true,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.style.link = safe_link(&dest_url);
            }
            Tag::Table(_) => {
                self.end_text();
                self.table = Some((Row { cells: Vec::new() }, Vec::new()));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Item | TagEnd::HtmlBlock => self.end_text(),
            TagEnd::Heading(_) => {
                self.end_text();
                self.heading = 0;
            }
            TagEnd::BlockQuote(_) => {
                self.end_text();
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some((language, text)) = self.code.take() {
                    self.blocks.push(Block::Code {
                        language,
                        text: text.trim_end_matches('\n').into(),
                        indent: self.indent(),
                    });
                }
            }
            TagEnd::List(_) => {
                self.end_text();
                self.lists.pop();
            }
            TagEnd::Emphasis => self.style.italic = false,
            TagEnd::Strong => self.style.bold = false,
            TagEnd::Strikethrough => self.style.strike = false,
            TagEnd::Link | TagEnd::Image => self.style.link = None,
            TagEnd::TableCell => self.row.push(Cell {
                spans: std::mem::take(&mut self.spans),
            }),
            TagEnd::TableHead => {
                let cells = std::mem::take(&mut self.row);
                if let Some((header, _)) = &mut self.table {
                    header.cells = cells;
                }
            }
            TagEnd::TableRow => {
                let cells = std::mem::take(&mut self.row);
                if let Some((_, rows)) = &mut self.table {
                    rows.push(Row { cells });
                }
            }
            TagEnd::Table => {
                if let Some((header, rows)) = self.table.take() {
                    self.blocks.push(Block::Table { header, rows });
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, text: &str) {
        match self.spans.last_mut() {
            Some(last)
                if (Span {
                    text: String::new(),
                    ..last.clone()
                }) == self.style =>
            {
                last.text.push_str(text);
            }
            _ => self.spans.push(Span {
                text: text.into(),
                ..self.style.clone()
            }),
        }
    }

    fn end_text(&mut self) {
        if self.spans.iter().all(|span| span.text.trim().is_empty()) {
            self.spans.clear();
            return;
        }
        let mut spans = std::mem::take(&mut self.spans);
        if let Some(last) = spans.last_mut() {
            last.text.truncate(last.text.trim_end().len());
        }
        self.blocks.push(Block::Text {
            spans,
            heading: self.heading,
            indent: self.indent(),
            marker: self.marker.take(),
            quote: self.quotes > 0,
        });
    }

    fn indent(&self) -> u8 {
        self.lists.len().min(8) as u8
    }
}

fn safe_link(url: &str) -> Option<String> {
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| {
            url.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        })
        .then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(block: &Block) -> String {
        match block {
            Block::Text { spans, .. } => spans.iter().map(|span| span.text.as_str()).collect(),
            Block::Code { text, .. } => text.clone(),
            _ => String::new(),
        }
    }

    #[test]
    fn a_reply_becomes_blocks() {
        let blocks = markdown(
            "# Fixed\nThe **parser** uses `Vec`.\n\n1. First\n2. Second\n   - nested\n\n\
             ```rust\nfn main() {}\n```\n\n> Careful\n\n---\nDone",
        );
        let shape: Vec<(String, u8, Option<String>)> = blocks
            .iter()
            .map(|block| match block {
                Block::Text { indent, marker, .. } => (text(block), *indent, marker.clone()),
                Block::Code { indent, .. } => (text(block), *indent, Some("code".into())),
                Block::Rule => ("---".into(), 0, None),
                Block::Table { .. } => ("table".into(), 0, None),
            })
            .collect();
        let expect = |text: &str, indent, marker: Option<&str>| {
            (text.to_string(), indent, marker.map(str::to_string))
        };
        assert_eq!(
            shape,
            [
                expect("Fixed", 0, None),
                expect("The parser uses Vec.", 0, None),
                expect("First", 1, Some("1.")),
                expect("Second", 1, Some("2.")),
                expect("nested", 2, Some("•")),
                expect("fn main() {}", 0, Some("code")),
                expect("Careful", 0, None),
                expect("---", 0, None),
                expect("Done", 0, None),
            ]
        );
        assert!(matches!(&blocks[0], Block::Text { heading: 1, .. }));
        assert!(matches!(&blocks[6], Block::Text { quote: true, .. }));
        let Block::Text { spans, .. } = &blocks[1] else {
            panic!();
        };
        assert!(spans[1].bold && spans[1].text == "parser");
        assert!(spans[3].code && spans[3].text == "Vec");
    }

    #[test]
    fn tables_and_tasks() {
        let blocks = markdown("| a | b |\n|---|---|\n| 1 | **2** |\n\n- [x] done\n- [ ] open");
        let Block::Table { header, rows } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        assert_eq!(header.cells.len(), 2);
        assert!(rows[0].cells[1].spans[0].bold);
        assert!(matches!(&blocks[1], Block::Text { marker: Some(m), .. } if m == "☑"));
        assert!(matches!(&blocks[2], Block::Text { marker: Some(m), .. } if m == "☐"));
    }

    #[test]
    fn only_web_and_mail_links_open() {
        let link = |text: &str| match &markdown(text)[0] {
            Block::Text { spans, .. } => spans[0].link.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            link("[a](https://example.com)").as_deref(),
            Some("https://example.com")
        );
        for bad in [
            "[a](javascript:x)",
            "[a](file:///etc/hosts)",
            "[a](sms:1)",
            "[a](é)",
        ] {
            assert_eq!(link(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_reply_that_is_still_coming_reads_too() {
        for text in ["```rust\nfn ma", "**bo", "| a |", "- ", "1. x\n   ```"] {
            markdown(text);
        }
        assert!(matches!(
            &markdown("```rust\nfn ma")[0],
            Block::Code { text, .. } if text == "fn ma"
        ));
    }
}
