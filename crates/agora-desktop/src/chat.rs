//! The conversation: messages with what the model did (thinking, searches, tool calls on
//! this computer), and the box messages are written in.

use agora_core::api::Message;
use egui::{Align, Key, Layout, Modifiers, RichText, Ui};
use serde_json::Value;

use crate::app::{App, Connection, tool_summary};
use crate::icons::{Icon, icon_button};
use crate::{markdown, theme};

/// The widest the conversation is drawn.
const COLUMN: f32 = 820.0;

impl App {
    pub fn chat_ui(&mut self, ui: &mut Ui) {
        egui::Panel::top("chat-head").frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 8))).show(ui, |ui| self.head_ui(ui));
        egui::Panel::bottom("composer").frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10))).show(ui, |ui| self.composer_ui(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 0))).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                column(ui, |ui| self.messages_ui(ui));
            });
        });
    }

    fn head_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let title = if self.s.chat.title.is_empty() || self.s.chat.id.is_none() { "New chat" } else { &self.s.chat.title };
            ui.label(RichText::new(title).strong().size(15.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let side =
                    icon_button(ui, Icon::Laptop, if self.s.side_open { "Hide this computer's panel" } else { "Show what this computer can do for the model" });
                if side.clicked() {
                    self.s.side_open = !self.s.side_open;
                }
                let name = self.current_model().map(|m| m.name.clone()).unwrap_or_else(|| "Choose a model".into());
                let before = self.s.model.clone();
                egui::ComboBox::from_id_salt("model").selected_text(name).show_ui(ui, |ui| {
                    for m in &self.s.models {
                        ui.selectable_value(&mut self.s.model, m.id.clone(), &m.name).on_hover_text(format!("{} · {}", m.provider, m.model));
                    }
                    if self.s.models.is_empty() {
                        ui.weak("No models are available to you yet.");
                    }
                });
                if before != self.s.model {
                    self.apply_settings();
                }
            });
        });
    }

    fn messages_ui(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        if self.s.chat.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Loading the conversation…");
            });
            return;
        }
        if self.s.chat.messages.is_empty() && self.s.chat.streaming.is_none() {
            self.welcome_ui(ui);
        }
        let streaming = self.s.chat.streaming.clone();
        let messages = std::mem::take(&mut self.s.chat.messages);
        let mut undo = None;
        for m in &messages {
            if m.role == "user" {
                user_message(ui, m);
            } else {
                let live = streaming.as_deref() == Some(m.id.as_str());
                let files = self.s.changed.iter().find(|c| c.message == m.id).map_or(0, |c| c.paths.len());
                if assistant_message(ui, &mut self.s.md, m, live, files, streaming.is_none() && !self.s.undoing) {
                    undo = Some(m.id.clone());
                }
            }
            ui.add_space(14.0);
        }
        self.s.chat.messages = messages;
        if let Some(id) = undo {
            self.ask_undo(&id);
        }
        if streaming.as_deref() == Some("") {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Sending…");
            });
        }
        if let Some(e) = &self.s.chat.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.add_space(10.0);
    }

    fn welcome_ui(&mut self, ui: &mut Ui) {
        ui.add_space((ui.ctx().content_rect().height() * 0.22).clamp(20.0, 260.0));
        ui.vertical_centered(|ui| {
            ui.add(Icon::Sparkle.sized(ui, crate::icons::IconSize::Large));
            ui.add_space(6.0);
            let org = self.s.me.as_ref().map(|m| m.organization.clone()).unwrap_or_default();
            ui.label(RichText::new(if org.is_empty() { "Agora".to_string() } else { org }).heading());
            ui.add_space(4.0);
            let mut can: Vec<&str> = Vec::new();
            if self.s.policy.code.is_some() {
                can.push(if self.s.workspace.is_some() {
                    "work on the open project in its dev container"
                } else {
                    "work on a project folder (open one on the right)"
                });
            }
            if self.s.policy.browser.is_some() {
                can.push("use a browser window");
            }
            if !self.s.policy.connectors.is_empty() {
                can.push("use your local connectors");
            }
            ui.weak(if can.is_empty() { "Ask anything.".to_string() } else { format!("Ask anything. On this computer the model can {}.", list(&can)) });
        });
    }

    fn composer_ui(&mut self, ui: &mut Ui) {
        column(ui, |ui| {
            if let Some(notice) = self.s.me.as_ref().and_then(|m| m.notice.clone()).filter(|n| !n.trim().is_empty()) {
                ui.label(RichText::new(notice).small().weak());
            }
            if let Some(notice) = self.s.notice.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().warn_fg_color, notice);
                    if ui.small_button("×").clicked() {
                        self.s.notice = None;
                    }
                });
            }
            let busy = self.s.chat.streaming.is_some();
            let id = ui.make_persistent_id("message");
            // the files that go with the message
            if !self.s.attachments.is_empty() {
                let mut remove = None;
                ui.horizontal_wrapped(|ui| {
                    for (n, a) in self.s.attachments.iter().enumerate() {
                        theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 3)).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("{} · {}", a.name, size(a.size))).small());
                                if ui.small_button("×").on_hover_text("Don't send this file").clicked() {
                                    remove = Some(n);
                                }
                            });
                        });
                    }
                });
                if let Some(n) = remove {
                    self.s.attachments.remove(n);
                }
            }
            // slash commands that match what is typed
            let matches: Vec<agora_core::commands::Command> = agora_core::commands::matching(&self.s.commands, &self.s.input).into_iter().cloned().collect();
            if !matches.is_empty() {
                let mut chosen = None;
                theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().id_salt("commands").max_height(190.0).show(ui, |ui| {
                        for c in &matches {
                            ui.horizontal(|ui| {
                                if ui.link(RichText::new(format!("/{}", c.name)).monospace()).clicked() {
                                    chosen = Some(c.name.clone());
                                }
                                ui.label(RichText::new(&c.description).weak());
                                if !c.source.label().is_empty() {
                                    ui.label(RichText::new(c.source.label()).small().weak());
                                }
                            });
                        }
                    });
                    ui.label(RichText::new("Tab completes the first one.").small().weak());
                });
                if ui.memory(|m| m.has_focus(id)) && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
                    chosen = Some(matches[0].name.clone());
                }
                if let Some(name) = chosen {
                    self.s.input = format!("/{name} ");
                    self.s.focus_input = true;
                    // the cursor goes to the end
                    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                        let end = egui::text::CCursor::new(self.s.input.chars().count());
                        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                        state.store(ui.ctx(), id);
                    }
                }
            }
            // Enter sends, Shift+Enter starts a new line.
            let enter = ui.memory(|m| m.has_focus(id))
                && ui.input_mut(|i| !i.modifiers.shift && (i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::COMMAND, Key::Enter)));
            let response = ui.add(
                egui::TextEdit::multiline(&mut self.s.input)
                    .id(id)
                    .hint_text("Message… (Enter sends, Shift+Enter for a new line, / for commands)")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .margin(egui::Margin::symmetric(10, 8))
                    .background_color(ui.visuals().faint_bg_color),
            );
            if std::mem::take(&mut self.s.focus_input) {
                response.request_focus();
            }
            if response.changed() && self.s.input == "/" {
                self.load_commands();
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                self.toggles_ui(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if busy {
                        if ui.add(egui::Button::image_and_text(Icon::Stop.image(ui), "Stop")).clicked() {
                            self.stop();
                        }
                    } else {
                        let ready = (!self.s.input.trim().is_empty() || !self.s.attachments.is_empty()) && !self.s.chat.loading;
                        let send = ui.add_enabled(ready, egui::Button::image_and_text(Icon::Send.mono(ui.visuals().text_color()), "Send"));
                        if (send.clicked() || enter) && ready {
                            self.send();
                        }
                    }
                });
            });
        });
    }

    /// What the next answer may use on this computer.
    fn toggles_ui(&mut self, ui: &mut Ui) {
        let offline = self.s.connection != Connection::Online;
        let sees = self.current_model().is_some_and(|m| m.vision);
        let why = if sees { "Send images or PDFs with the message (or drop them on the window)" } else { "This model can't read images or PDFs" };
        if ui
            .add_enabled(sees, egui::Button::image_and_text(Icon::Plus.mono(ui.visuals().text_color()), "Attach"))
            .on_hover_text(why)
            .on_disabled_hover_text(why)
            .clicked()
        {
            self.pick_files();
        }
        let model_tools = self.current_model().is_none_or(|m| m.tools);
        if let Some(m) = self.current_model().filter(|m| m.web_search) {
            let _ = m;
            chip(ui, &mut self.s.web, Icon::Search, "Web", "Let the model search the web", true);
        }
        let cloud = self.s.policy.cloud && self.s.use_cloud;
        if self.s.policy.code.is_some() {
            let ready = self.s.workspace.is_some() && !offline && model_tools && !cloud;
            let why = if cloud {
                "Server is on: the model works in your cloud environment instead"
            } else if self.s.workspace.is_none() {
                "Open a project folder on the right first"
            } else if offline {
                "Not connected to the server right now"
            } else if !model_tools {
                "This model can't use tools"
            } else {
                "Let the model read and change the project and run commands in its dev container"
            };
            let mut on = self.s.use_code && ready;
            if chip(ui, &mut on, Icon::Terminal, "Code", why, ready) {
                self.s.use_code = on;
            }
        }
        if self.s.policy.cloud {
            let ready = !offline && model_tools;
            let why = if offline {
                "Not connected to the server right now"
            } else if !model_tools {
                "This model can't use tools"
            } else {
                "Let the model work on code in your cloud environment: a virtual machine on the server that keeps running when this computer is off (the chat's project has a folder there)"
            };
            let mut on = self.s.use_cloud && ready;
            if chip(ui, &mut on, Icon::Container, "Server", why, ready) {
                self.s.use_cloud = on;
            }
        }
        if self.s.policy.browser.is_some() {
            let ready = !offline && model_tools;
            let mut on = self.s.use_browser && ready;
            if chip(ui, &mut on, Icon::Globe, "Browser", "Let the model open pages and act in a browser window on this computer", ready) {
                self.s.use_browser = on;
            }
        }
        let connectors = self.s.policy.connectors.clone();
        if !connectors.is_empty() {
            let on = connectors
                .iter()
                .filter(|c| self.s.use_connectors.contains(&c.id) && self.s.connectors.iter().any(|s| s.id == c.id && s.status == "ready"))
                .count();
            let label = if on == 0 { "Connectors".to_string() } else { format!("Connectors ({on})") };
            ui.menu_button(label, |ui| {
                for c in &connectors {
                    let mut used = self.s.use_connectors.contains(&c.id);
                    let state = self.s.connectors.iter().find(|s| s.id == c.id);
                    let ready = state.is_some_and(|s| s.status == "ready");
                    let text = match state {
                        Some(s) if s.status == "failed" => format!("{} (not running)", c.name),
                        Some(s) if s.status == "starting" => format!("{} (starting…)", c.name),
                        _ => c.name.clone(),
                    };
                    if ui.add_enabled(ready, egui::Checkbox::new(&mut used, text)).on_hover_text(c.description.clone().unwrap_or_default()).changed() {
                        if used {
                            self.s.use_connectors.insert(c.id.clone());
                        } else {
                            self.s.use_connectors.remove(&c.id);
                        }
                    }
                }
            })
            .response
            .on_hover_text("Local connectors the model may use in the next answer");
        }
    }
}

/// A toggle with an icon. Returns whether it was clicked.
fn chip(ui: &mut Ui, on: &mut bool, icon: Icon, label: &str, hint: &str, enabled: bool) -> bool {
    let image = if *on { icon.image(ui) } else { icon.mono(ui.visuals().weak_text_color()) };
    let text = if *on { RichText::new(label) } else { RichText::new(label).weak() };
    let button = egui::Button::image_and_text(image, text).selected(*on);
    let response = ui.add_enabled(enabled, button).on_hover_text(hint).on_disabled_hover_text(hint);
    if response.clicked() {
        *on = !*on;
        return true;
    }
    false
}

/// "a", "a and b", "a, b and c".
fn list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => a.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Centers the conversation in a column of comfortable width.
fn column(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let pad = ((width - COLUMN) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width((width - 2.0 * pad).max(100.0));
            add(ui);
        });
    });
}

fn user_message(ui: &mut Ui, m: &Message) {
    let width = ui.available_width();
    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
        theme::card(ui.visuals()).show(ui, |ui| {
            ui.set_max_width(width * 0.8);
            ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                for p in m.parts.iter().filter(|p| p["type"] == "attachment") {
                    let n = p["size"].as_u64().unwrap_or(0) as usize;
                    ui.label(RichText::new(format!("📎 {} · {}", p["name"].as_str().unwrap_or("file"), size(n))).small().weak());
                }
                if !m.content.is_empty() {
                    ui.label(&m.content);
                }
            });
        });
    });
}

/// An answer. `files`: how many files it changed that can be put back; returns whether the
/// person asked for that.
fn assistant_message(ui: &mut Ui, md: &mut markdown::Cache, m: &Message, live: bool, files: usize, may_undo: bool) -> bool {
    let mut undo = false;
    let id = egui::Id::new(("msg", &m.id));
    for (n, part) in m.parts.iter().enumerate() {
        part_ui(ui, id.with(n), part, live);
    }
    if !m.content.is_empty() {
        let blocks = md.get(&m.id, &m.content);
        markdown::show(ui, id, &blocks);
    }
    if live {
        if m.content.is_empty() && m.parts.iter().all(|p| p["status"] != "running") {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Thinking…");
            });
        } else {
            ui.spinner();
        }
        return false;
    }
    if let Some(e) = &m.error {
        ui.colored_label(ui.visuals().error_fg_color, e);
    }
    ui.horizontal(|ui| {
        let mut about: Vec<String> = Vec::new();
        if let Some(model) = m.model_name.as_deref().filter(|n| !n.is_empty()) {
            about.push(model.to_string());
        }
        if m.status == "stopped" {
            about.push("stopped".into());
        }
        if m.input_tokens + m.output_tokens > 0 {
            about.push(format!("{} tokens", thousands(m.input_tokens + m.output_tokens)));
        }
        if m.cost_usd > 0.0 {
            about.push(format!("${:.4}", m.cost_usd));
        }
        if let Some(ms) = m.duration_ms {
            about.push(format!("{:.1} s", ms as f64 / 1000.0));
        }
        ui.label(RichText::new(about.join(" · ")).small().weak());
        if !m.content.is_empty() && ui.small_button("Copy").on_hover_text("Copy the answer").clicked() {
            ui.ctx().copy_text(m.content.clone());
        }
        if files > 0 {
            let label = if files == 1 { "Undo the file change".to_string() } else { format!("Undo {files} file changes") };
            let hint = "Puts the files this answer wrote or edited back as they were before it. What commands changed isn't covered.";
            if ui.add_enabled(may_undo, egui::Button::new(label).small()).on_hover_text(hint).clicked() {
                undo = true;
            }
        }
    });
    undo
}

/// A file size as people read it.
fn size(bytes: usize) -> String {
    if bytes >= 1_000_000 { format!("{:.1} MB", bytes as f64 / 1e6) } else { format!("{} kB", bytes.div_ceil(1000)) }
}

fn thousands(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Something the model did besides writing: thinking, a search, a tool call.
fn part_ui(ui: &mut Ui, id: egui::Id, part: &Value, live: bool) {
    let text = |key: &str| part[key].as_str().unwrap_or_default();
    match text("type") {
        "reasoning" => {
            egui::CollapsingHeader::new(RichText::new("Thinking").weak()).id_salt(id).show(ui, |ui| {
                ui.label(RichText::new(text("text")).weak());
            });
        }
        "search" | "knowledge" => {
            let results = part["results"].as_array().cloned().unwrap_or_default();
            let what = if text("type") == "knowledge" { format!("{}: ", text("source")) } else { String::new() };
            let status = match text("status") {
                "running" => "…".to_string(),
                "error" => " — failed".to_string(),
                _ => format!(" — {} results", results.len()),
            };
            egui::CollapsingHeader::new(RichText::new(format!("Searched {what}“{}”{status}", text("query"))).weak()).id_salt(id).icon(|_, _, _| {}).show(
                ui,
                |ui| {
                    for r in &results {
                        let (title, url) = (r["title"].as_str().unwrap_or_default(), r["url"].as_str().unwrap_or_default());
                        web_link(ui, if title.is_empty() { url } else { title }, url);
                    }
                    if let Some(e) = part["error"].as_str() {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                },
            );
        }
        "fetch" => {
            ui.horizontal(|ui| {
                ui.add(Icon::Globe.mono(ui.visuals().weak_text_color()));
                ui.label(RichText::new("Read").weak());
                web_link(ui, if text("title").is_empty() { text("url") } else { text("title") }, text("url"));
            });
        }
        "tool" if part["agent"].is_string() => {
            // a sub-agent's call: set in under it
            ui.horizontal(|ui| {
                ui.add_space(18.0);
                ui.vertical(|ui| tool_part(ui, id, part, live));
            });
        }
        "tool" => tool_part(ui, id, part, live),
        "agent" => {
            let status = text("status");
            let steps = part["steps"].as_u64().unwrap_or(0);
            let about = match status {
                "running" if live => format!("working… {steps} steps"),
                "running" => "interrupted".to_string(),
                "done" => format!("{steps} steps"),
                "stopped" => "stopped".to_string(),
                _ => "failed".to_string(),
            };
            theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::CollapsingHeader::new(format!("Sub-agent: {} — {about}", text("description"))).id_salt(id).show(ui, |ui| {
                    ui.label(RichText::new(clip(text("prompt"), 2000)).weak());
                    if !text("output").is_empty() {
                        output_block(ui, id.with("out"), text("output"), false);
                    }
                    if !text("error").is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, clip(text("error"), 600));
                    }
                });
            });
            ui.add_space(3.0);
        }
        "compaction" => {
            let line = match text("status") {
                "running" if live => "Summarizing the conversation to make room…",
                "done" => "The earlier conversation was summarized to make room.",
                _ => "The conversation could not be summarized.",
            };
            ui.label(RichText::new(line).small().weak());
        }
        _ => {}
    }
}

/// A link that opens in the person's browser: web addresses only, whatever a result claims.
fn web_link(ui: &mut Ui, label: &str, url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") {
        ui.hyperlink_to(label, url);
    } else {
        ui.label(label);
    }
}

/// A tool call on this computer: what it was, how it went, and its output on demand.
fn tool_part(ui: &mut Ui, id: egui::Id, part: &Value, live: bool) {
    let text = |key: &str| part[key].as_str().unwrap_or_default();
    let (tool, status) = (text("tool"), text("status"));
    let icon = match text("feature") {
        "code" => Icon::Terminal,
        "browser" => Icon::Globe,
        _ => Icon::Plug,
    };
    let running = status == "running" && live;
    let summary = match part["connector"].as_str() {
        Some(c) => format!("{c}: {}", tool_summary(tool, &part["input"])),
        None => tool_summary(tool, &part["input"]),
    };
    theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let mut open = state.is_open();
        let header = ui
            .horizontal(|ui| {
                ui.add(icon.image(ui));
                let label = if tool == "run_command" { RichText::new(&summary).monospace() } else { RichText::new(&summary) };
                ui.add(egui::Label::new(label).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| match status {
                    "running" if running => {
                        ui.spinner();
                    }
                    "running" => {
                        ui.label(RichText::new("interrupted").small().weak());
                    }
                    "done" => {
                        ui.add(Icon::Success.image(ui));
                    }
                    "denied" => {
                        ui.label(RichText::new("declined").small().color(theme::WARN));
                    }
                    "blocked" => {
                        ui.label(RichText::new("blocked by policy").small().color(theme::WARN));
                    }
                    "timeout" => {
                        ui.label(RichText::new("timed out").small().color(theme::DANGER));
                    }
                    _ => {
                        ui.add(Icon::Error.image(ui));
                    }
                });
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if header.clicked() {
            open = !open;
        }
        let mut state = state;
        state.set_open(open);
        state.store(ui.ctx());
        let output = text("output");
        let error = text("error");
        for f in part["media"].as_array().into_iter().flatten() {
            ui.label(RichText::new(format!("Shown to the model: {}", f["name"].as_str().unwrap_or("file"))).small().weak());
        }
        if open {
            match tool {
                "run_command" => markdown::code_block(ui, id.with("in"), "command", part["input"]["command"].as_str().unwrap_or_default()),
                "edit_file" => {
                    let diff =
                        agora_core::tools::diff_preview(part["input"]["old"].as_str().unwrap_or_default(), part["input"]["new"].as_str().unwrap_or_default());
                    diff_block(ui, id.with("in"), &diff);
                }
                "write_file" => markdown::code_block(
                    ui,
                    id.with("in"),
                    part["input"]["path"].as_str().unwrap_or("file"),
                    &clip(part["input"]["content"].as_str().unwrap_or_default(), 6000),
                ),
                _ => {
                    if part["input"].as_object().is_some_and(|o| !o.is_empty()) {
                        markdown::code_block(ui, id.with("in"), "input", &serde_json::to_string_pretty(&part["input"]).unwrap_or_default());
                    }
                }
            }
        }
        // the output while it runs, and afterwards when opened
        if (open || running) && !output.is_empty() {
            output_block(ui, id.with("out"), output, running);
        }
        if !error.is_empty() && (open || status != "done") {
            ui.label(RichText::new(clip(error, 600)).small().color(if status == "denied" || status == "blocked" {
                theme::WARN
            } else {
                ui.visuals().error_fg_color
            }));
        }
    });
    ui.add_space(3.0);
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() > max { s.chars().take(max).collect::<String>() + "\n…" } else { s.to_string() }
}

fn output_block(ui: &mut Ui, id: egui::Id, output: &str, follow: bool) {
    theme::code_frame(ui.visuals()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::both().id_salt(id).max_height(260.0).stick_to_bottom(follow).show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(output.trim_end()).monospace()).extend());
        });
    });
}

/// Removed lines red, added lines green.
pub fn diff_block(ui: &mut Ui, id: egui::Id, diff: &str) {
    theme::code_frame(ui.visuals()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::both().id_salt(id).max_height(300.0).show(ui, |ui| {
            for line in diff.lines() {
                let color = match line.chars().next() {
                    Some('+') => theme::SUCCESS,
                    Some('-') => ui.visuals().error_fg_color,
                    _ => ui.visuals().text_color(),
                };
                ui.add(egui::Label::new(RichText::new(line).monospace().color(color)).extend());
            }
        });
    });
}
