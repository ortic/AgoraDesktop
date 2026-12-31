//! Markdown as the models write it, drawn with egui: paragraphs, headings, lists, quotes,
//! tables and code blocks with a copy button. Raw HTML is shown as text, never interpreted.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{RichText, Ui};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text {
        spans: Vec<Span>,
        /// nesting depth of the list (or quote) it is in
        indent: u8,
        /// `•`, `1.`, `☐`, `☑` in front of a list item's first block
        marker: Option<String>,
        /// 0: body text; 1–6: a heading
        heading: u8,
        quote: bool,
    },
    Code {
        lang: String,
        text: String,
    },
    Rule,
    /// rows of cells; the first row is the header
    Table(Vec<Vec<Vec<Span>>>),
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    spans: Vec<Span>,
    bold: u8,
    italic: u8,
    strike: u8,
    link: Option<String>,
    /// open lists: the next number of an ordered one
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    heading: u8,
    quote: u8,
    code: Option<(String, String)>,
    table: Option<Vec<Vec<Vec<Span>>>>,
    row: Vec<Vec<Span>>,
}

impl Builder {
    fn text(&mut self, text: &str, code: bool) {
        if let Some((_, body)) = &mut self.code {
            body.push_str(text);
            return;
        }
        self.spans.push(Span {
            text: text.to_string(),
            bold: self.bold > 0 || self.heading > 0,
            italic: self.italic > 0,
            code,
            strike: self.strike > 0,
            link: self.link.clone(),
        });
    }

    fn flush(&mut self) {
        if self.table.is_some() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        if spans.iter().all(|s| s.text.trim().is_empty()) && self.marker.is_none() {
            return;
        }
        self.blocks.push(Block::Text {
            spans,
            indent: (self.lists.len() as u8).saturating_sub(1) + self.quote,
            marker: self.marker.take(),
            heading: self.heading,
            quote: self.quote > 0,
        });
    }
}

pub fn parse(text: &str) -> Vec<Block> {
    let mut b = Builder::default();
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    b.flush();
                    b.heading = level as u8;
                }
                Tag::BlockQuote(_) => {
                    b.flush();
                    b.quote += 1;
                }
                Tag::CodeBlock(kind) => {
                    b.flush();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => l.split([' ', ',']).next().unwrap_or_default().to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    b.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    b.flush();
                    b.lists.push(start);
                }
                Tag::Item => {
                    b.flush();
                    b.marker = Some(match b.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".into(),
                    });
                }
                Tag::Emphasis => b.italic += 1,
                Tag::Strong => b.bold += 1,
                Tag::Strikethrough => b.strike += 1,
                Tag::Link { dest_url, .. } => b.link = Some(dest_url.to_string()),
                Tag::Image { dest_url, .. } => b.link = Some(dest_url.to_string()),
                Tag::Table(_) => {
                    b.flush();
                    b.table = Some(Vec::new());
                }
                Tag::TableHead | Tag::TableRow => b.row.clear(),
                Tag::TableCell => b.spans.clear(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => b.flush(),
                TagEnd::Heading(_) => {
                    b.flush();
                    b.heading = 0;
                }
                TagEnd::BlockQuote(_) => {
                    b.flush();
                    b.quote = b.quote.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, text)) = b.code.take() {
                        b.blocks.push(Block::Code { lang, text: text.trim_end_matches('\n').to_string() });
                    }
                }
                TagEnd::List(_) => {
                    b.flush();
                    b.lists.pop();
                }
                TagEnd::Item => b.flush(),
                TagEnd::Emphasis => b.italic = b.italic.saturating_sub(1),
                TagEnd::Strong => b.bold = b.bold.saturating_sub(1),
                TagEnd::Strikethrough => b.strike = b.strike.saturating_sub(1),
                TagEnd::Link | TagEnd::Image => b.link = None,
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut b.spans);
                    b.row.push(cell);
                }
                TagEnd::TableHead | TagEnd::TableRow => {
                    let row = std::mem::take(&mut b.row);
                    if let Some(t) = &mut b.table {
                        t.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some(t) = b.table.take() {
                        b.blocks.push(Block::Table(t));
                    }
                }
                _ => {}
            },
            Event::Text(t) => b.text(&t, false),
            Event::Code(t) => b.text(&t, true),
            Event::Html(t) | Event::InlineHtml(t) => b.text(&t, false),
            Event::SoftBreak => b.text(" ", false),
            Event::HardBreak => b.text("\n", false),
            Event::Rule => {
                b.flush();
                b.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => b.marker = Some(if done { "☑" } else { "☐" }.into()),
            _ => {}
        }
    }
    b.flush();
    // a code block still open while the answer streams
    if let Some((lang, text)) = b.code.take() {
        b.blocks.push(Block::Code { lang, text });
    }
    b.blocks
}

/// Parsed answers, by message: an answer is parsed again only when its text changed.
#[derive(Default)]
pub struct Cache {
    parsed: HashMap<String, (usize, Arc<Vec<Block>>)>,
}

impl Cache {
    pub fn get(&mut self, key: &str, text: &str) -> Arc<Vec<Block>> {
        match self.parsed.get(key) {
            Some((len, blocks)) if *len == text.len() => blocks.clone(),
            _ => {
                let blocks = Arc::new(parse(text));
                self.parsed.insert(key.to_string(), (text.len(), blocks.clone()));
                blocks
            }
        }
    }

    pub fn clear(&mut self) {
        self.parsed.clear();
    }
}

fn spans_ui(ui: &mut Ui, spans: &[Span], heading: u8) {
    for s in spans {
        let mut text = RichText::new(&s.text);
        if s.code {
            text = text.code();
        }
        if s.bold {
            text = text.strong();
        }
        if s.italic {
            text = text.italics();
        }
        if s.strike {
            text = text.strikethrough();
        }
        text = match heading {
            1 => text.size(21.0),
            2 => text.size(18.0),
            3 => text.size(16.0),
            _ => text,
        };
        match &s.link {
            // only web links open; anything else a model wrote is shown as text
            Some(url) if url.starts_with("https://") || url.starts_with("http://") => {
                ui.hyperlink_to(text, url).on_hover_text(url);
            }
            _ => {
                ui.label(text);
            }
        }
    }
}

/// Draws blocks. `id` distinguishes the scroll areas of code blocks between messages.
pub fn show(ui: &mut Ui, id: egui::Id, blocks: &[Block]) {
    for (n, block) in blocks.iter().enumerate() {
        match block {
            Block::Text { spans, indent, marker, heading, quote } => {
                if *heading > 0 && n > 0 {
                    ui.add_space(6.0);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if *indent > 0 {
                        ui.add_space(*indent as f32 * 18.0);
                    }
                    if *quote {
                        ui.label(RichText::new("▎ ").weak());
                    }
                    if let Some(m) = marker {
                        ui.label(RichText::new(format!("{m} ")).weak());
                    }
                    spans_ui(ui, spans, *heading);
                });
                if marker.is_none() || *heading > 0 {
                    ui.add_space(3.0);
                }
            }
            Block::Code { lang, text } => code_block(ui, id.with(n), lang, text),
            Block::Rule => {
                ui.separator();
            }
            Block::Table(rows) => {
                egui::ScrollArea::horizontal().id_salt(id.with(("table", n))).show(ui, |ui| {
                    egui::Grid::new(id.with(("grid", n))).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                        for (r, row) in rows.iter().enumerate() {
                            for cell in row {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    if r == 0 {
                                        let strong: Vec<Span> = cell
                                            .iter()
                                            .cloned()
                                            .map(|mut s| {
                                                s.bold = true;
                                                s
                                            })
                                            .collect();
                                        spans_ui(ui, &strong, 0);
                                    } else {
                                        spans_ui(ui, cell, 0);
                                    }
                                });
                            }
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(4.0);
            }
        }
    }
}

/// Code with its language and a copy button; long lines scroll sideways.
pub fn code_block(ui: &mut Ui, id: egui::Id, lang: &str, text: &str) {
    block(ui, lang, text, |ui, label| {
        egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| ui.add(label.extend()));
    });
}

/// Like `code_block`, with long lines wrapped: for what the person has to read before allowing it.
pub fn wrapped_block(ui: &mut Ui, lang: &str, text: &str) {
    block(ui, lang, text, |ui, label| {
        ui.add(label.wrap());
    });
}

fn block(ui: &mut Ui, lang: &str, text: &str, body: impl FnOnce(&mut Ui, egui::Label)) {
    crate::theme::code_frame(ui.visuals()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(if lang.is_empty() { "code" } else { lang }).small().weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(text.to_owned());
                }
            });
        });
        body(ui, egui::Label::new(RichText::new(text).monospace()));
    });
    ui.add_space(4.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn lists_headings_and_code() {
        let blocks = parse(
            "# Title\n\nSome **bold** and `code` and [a link](https://example.com).\n\n1. one\n2. two\n   - nested\n\n```rust\nfn main() {}\n```\n\n- [x] done\n",
        );
        let kinds: Vec<String> = blocks
            .iter()
            .map(|b| match b {
                Block::Text { spans, indent, marker, heading, .. } => {
                    format!("{}{}{}:{}", "#".repeat(*heading as usize), ">".repeat(*indent as usize), marker.clone().unwrap_or_default(), plain(spans))
                }
                Block::Code { lang, text } => format!("code[{lang}]:{text}"),
                Block::Rule => "rule".into(),
                Block::Table(_) => "table".into(),
            })
            .collect();
        assert_eq!(kinds, ["#:Title", ":Some bold and code and a link.", "1.:one", "2.:two", ">•:nested", "code[rust]:fn main() {}", "☑:done"]);
        let Block::Text { spans, .. } = &blocks[1] else { panic!() };
        assert!(spans.iter().any(|s| s.bold && s.text == "bold"));
        assert!(spans.iter().any(|s| s.code && s.text == "code"));
        assert!(spans.iter().any(|s| s.link.as_deref() == Some("https://example.com")));
    }

    #[test]
    fn tables_and_open_code_blocks() {
        let blocks = parse("| a | b |\n|---|---|\n| 1 | 2 |\n\n```sh\necho hi");
        let Block::Table(rows) = &blocks[0] else { panic!("no table: {blocks:?}") };
        assert_eq!(rows.len(), 2);
        assert_eq!(plain(&rows[1][1]), "2");
        assert_eq!(blocks[1], Block::Code { lang: "sh".into(), text: "echo hi".into() });
    }
}
