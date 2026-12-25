//! The conversation: messages with what the model did (thinking, searches, tool calls on
//! this computer), and the box messages are written in.

use agora_core::api::{Message, ProjectSummary};
use egui::{Align, Key, Layout, Modifiers, RichText, Ui};
use serde_json::Value;

use std::collections::HashMap;

use crate::app::{App, Connection, EFFORTS, Picture, clock, tool_summary};
use crate::icons::{Icon, icon_button};
use crate::{markdown, theme};

/// The widest the conversation is drawn.
const COLUMN: f32 = 820.0;

/// What the person did to a message.
enum Act {
    Undo(String),
    /// edit a sent message: its id and text
    Edit(String, String),
    SendEdit,
    CancelEdit,
    /// show the branch of this message
    Branch(String),
    Regenerate(String),
    /// a server-side tool call: allow or decline
    Decide(String, bool),
    Picture(String),
    /// open another chat (a sub-agent's)
    Open(String),
}

/// What drawing a message needs besides the message.
struct Show<'a> {
    pictures: &'a HashMap<String, Picture>,
    acts: Vec<Act>,
}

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
            let title = if self.s.chat.title.is_empty() || self.s.chat.id.is_none() { "New chat".to_string() } else { self.s.chat.title.clone() };
            let title = if self.s.chat.pinned { format!("★ {title}") } else { title };
            let head = ui.add(egui::Label::new(RichText::new(title).strong().size(15.0)).truncate().sense(egui::Sense::click()));
            if head.double_clicked()
                && let Some(id) = self.s.chat.id.clone()
            {
                self.s.rename = Some((id, self.s.chat.title.clone()));
            }
            if let Some(p) = self.s.chat.project_id.as_ref().and_then(|p| self.s.projects.iter().find(|x| &x.id == p)) {
                ui.label(RichText::new(&p.name).small().weak()).on_hover_text("The chat's project");
            }
            if let Some(s) = &self.s.chat.schedule {
                ui.label(RichText::new(format!("⏰ {}", s["label"].as_str().unwrap_or_default())).small().weak()).on_hover_text(format!(
                    "Next {}: “{}”  (/schedule off ends it)",
                    clock(s["next"].as_str().unwrap_or_default()),
                    s["prompt"].as_str().unwrap_or_default()
                ));
            }
            if let Some(t) = self.s.chat.continue_until.clone().filter(|t| t.as_str() > chrono::Utc::now().to_rfc3339().as_str()) {
                ui.label(RichText::new(format!("↻ until {}", clock(&t))).small().weak())
                    .on_hover_text("/continue: “continue” is sent whenever the answer stops (/continue off ends it)");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.chat_menu(ui);
                let side =
                    icon_button(ui, Icon::Laptop, if self.s.side_open { "Hide this computer's panel" } else { "Show what this computer can do for the model" });
                if side.clicked() {
                    self.s.side_open = !self.s.side_open;
                }
                // open wherever one looks: also with the panel hidden
                if self.host.ssh().is_open() {
                    let n = self.host.ssh().active();
                    let text = if n > 0 { format!("SSH bridge: {n} running") } else { "SSH bridge open".to_string() };
                    if ui
                        .add(egui::Button::new(RichText::new(text).small().color(theme::WARN)).small())
                        .on_hover_text("Chats can run commands on hosts through this computer. Click to see them, and to end them.")
                        .clicked()
                    {
                        self.s.bridge_log_open = true;
                    }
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
                    if let Some(id) = self.s.chat.id.clone() {
                        self.update_chat(&id, serde_json::json!({ "modelId": self.s.model }));
                    }
                }
            });
        });
    }

    /// The chat's menu: rename, pin, instructions, project, export, delete.
    fn chat_menu(&mut self, ui: &mut Ui) {
        let id = self.s.chat.id.clone();
        ui.menu_button("⋯", |ui| {
            if ui.add_enabled(id.is_some(), egui::Button::new("Rename…")).clicked() {
                self.s.rename = id.clone().map(|i| (i, self.s.chat.title.clone()));
                ui.close();
            }
            if ui.add_enabled(id.is_some(), egui::Button::new(if self.s.chat.pinned { "Unpin" } else { "Pin" })).clicked() {
                self.s.chat.pinned = !self.s.chat.pinned;
                if let Some(id) = &id {
                    self.toggle_pin(id);
                }
                ui.close();
            }
            let allowed = self.s.me.as_ref().is_none_or(|m| m.allow_user_system_prompt);
            let label = if self.s.chat.system_prompt.trim().is_empty() { "Instructions…" } else { "Instructions… (set)" };
            if ui.add_enabled(allowed, egui::Button::new(label)).on_hover_text("What the model should know and do in this chat").clicked() {
                self.s.instructions = Some(self.s.chat.system_prompt.clone());
                ui.close();
            }
            if self.s.projects_known {
                ui.menu_button("Project", |ui| {
                    let mut chosen = None;
                    if ui.selectable_label(self.s.chat.project_id.is_none(), "None").clicked() {
                        chosen = Some(None);
                    }
                    for p in &self.s.projects {
                        if ui.selectable_label(self.s.chat.project_id.as_deref() == Some(p.id.as_str()), &p.name).clicked() {
                            chosen = Some(Some(p.id.clone()));
                        }
                    }
                    if let Some(p) = chosen {
                        self.set_chat_project(p);
                        ui.close();
                    }
                });
            }
            if ui.add_enabled(!self.s.chat.messages.is_empty(), egui::Button::new("Save as Markdown…")).clicked() {
                self.export_chat();
                ui.close();
            }
            if ui.add_enabled(!self.s.chat.messages.is_empty(), egui::Button::new("Copy as Markdown")).clicked() {
                let md: Vec<String> = self
                    .s
                    .chat
                    .messages
                    .iter()
                    .map(|m| format!("## {}\n\n{}", if m.role == "user" { "You" } else { m.model_name.as_deref().unwrap_or("Assistant") }, m.content))
                    .collect();
                ui.ctx().copy_text(format!("# {}\n\n{}\n", self.s.chat.title, md.join("\n\n")));
                ui.close();
            }
            ui.separator();
            if ui.add_enabled(id.is_some(), egui::Button::new("Delete…")).clicked() {
                self.s.confirm_delete = id.clone().map(|i| (i, self.s.chat.title.clone()));
                ui.close();
            }
        })
        .response
        .on_hover_text("This chat");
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
        // a sub-agent's chat says whose it is
        if let Some(parent) = self.s.chat.parent.clone() {
            let agent = self.s.chat.agent.clone();
            let mut open = false;
            theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Sub-agent of").weak());
                    let title = if parent.title.trim().is_empty() { "a chat" } else { parent.title.as_str() };
                    open = ui.link(title).on_hover_text("Open the chat that started it").clicked();
                    if let (Some(dir), Some(branch)) = (agent["worktree"].as_str(), agent["branch"].as_str()) {
                        ui.label(RichText::new(format!("· worktree {dir} on branch {branch}")).weak());
                    }
                    if agent["background"] == true && agent["reported"] != true {
                        ui.label(RichText::new("· reports back when it is done").weak());
                    }
                });
            });
            ui.add_space(8.0);
            if open {
                self.open_chat(&parent.id);
                return;
            }
        }
        if self.s.chat.messages.is_empty() && self.s.chat.streaming.is_none() {
            self.welcome_ui(ui);
        }
        let streaming = self.s.chat.streaming.clone();
        let messages = std::mem::take(&mut self.s.chat.messages);
        let pictures = std::mem::take(&mut self.s.pictures);
        let mut show = Show { pictures: &pictures, acts: Vec::new() };
        let last = messages.last().map(|m| m.id.clone());
        for m in &messages {
            let siblings = self.siblings(m);
            let at = siblings.iter().position(|s| s == &m.id).unwrap_or(0);
            let nav = (siblings.len() > 1 && streaming.is_none()).then(|| (at, siblings.clone()));
            if m.role == "user" {
                let editing = self.s.editing.as_mut().filter(|(id, _)| id == &m.id).map(|(_, t)| t);
                user_message(ui, m, editing, nav, streaming.is_none(), &mut show);
            } else {
                let live = streaming.as_deref() == Some(m.id.as_str());
                let files = self.s.changed.iter().find(|c| c.message == m.id).map_or(0, |c| c.paths.len());
                let may = streaming.is_none() && !self.s.undoing;
                let queued = self.s.chat.queued.filter(|_| live);
                assistant_message(ui, &mut self.s.md, m, live, queued, files, may, nav, last.as_deref() == Some(m.id.as_str()), &mut show);
            }
            ui.add_space(14.0);
        }
        let acts = std::mem::take(&mut show.acts);
        self.s.pictures = pictures;
        self.s.chat.messages = messages;
        let mut send_edit = false;
        for act in acts {
            match act {
                Act::Undo(id) => self.ask_undo(&id),
                Act::CancelEdit => self.s.editing = None,
                Act::SendEdit => send_edit = true,
                Act::Edit(id, text) => self.s.editing = Some((id, text)),
                Act::Branch(id) => self.show_branch(&id),
                Act::Regenerate(id) => self.regenerate(&id),
                Act::Decide(call, allow) => self.decide_server(&call, allow),
                Act::Picture(id) => self.want_picture(&id),
                Act::Open(id) => self.open_chat(&id),
            }
        }
        if send_edit {
            self.send_edit();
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
            self.project_choice_ui(ui);
            ui.weak(if can.is_empty() { "Ask anything.".to_string() } else { format!("Ask anything. On this computer the model can {}.", list(&can)) });
        });
    }

    /// Which project a new chat is started in, in the middle of the page as in the web app: a large
    /// button with all of them, the latest ones as buttons, and what a project is for.
    fn project_choice_ui(&mut self, ui: &mut Ui) {
        if !self.s.projects_known || self.s.projects.is_empty() || self.s.chat.id.is_some() {
            return;
        }
        ui.add_space(10.0);
        let current = self.s.chat.project_id.as_ref().and_then(|id| self.s.projects.iter().find(|p| &p.id == id)).map(|p| p.name.clone());
        let color = if current.is_some() { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
        let text = match &current {
            Some(name) => format!("Project: {name}"),
            None => "No project: choose one".to_string(),
        };
        let mut button = egui::Button::new((Icon::Folder.image(ui), RichText::new(text).size(15.5).color(color), Icon::ChevronDown.mono(color)))
            .truncate()
            .corner_radius(10.0)
            .min_size(egui::vec2(260.0, 40.0));
        button = if current.is_some() {
            button.fill(theme::ACCENT.gamma_multiply(0.16)).stroke(egui::Stroke::new(1.5, theme::ACCENT))
        } else {
            button.stroke(egui::Stroke::new(1.0, ui.visuals().weak_text_color()))
        };
        // (a long name is cut off, not the page filled)
        let width = ui.available_width().min(460.0);
        let button = ui.allocate_ui(egui::vec2(width, 40.0), |ui| ui.vertical_centered(|ui| ui.add(button)).inner).inner;
        let button = button.on_hover_text("The project of this chat: its instructions and files go with every answer");
        if button.clicked() {
            self.load_projects();
        }
        let mut chosen = None;
        egui::Popup::menu(&button).align(egui::RectAlign::BOTTOM).width(340.0).show(|ui| {
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                if ui.selectable_label(self.s.chat.project_id.is_none(), "No project").clicked() {
                    chosen = Some(None);
                }
                for p in &self.s.projects {
                    let on = self.s.chat.project_id.as_deref() == Some(p.id.as_str());
                    let shared = if p.mine { String::new() } else { format!("shared by {}", p.owner) };
                    let row = ui.add(egui::Button::selectable(on, &p.name).truncate().right_text(RichText::new(shared).small().weak()));
                    let row = if p.description.is_empty() { row } else { row.on_hover_text(&p.description) };
                    if row.clicked() {
                        chosen = Some(Some(p.id.clone()));
                    }
                }
            });
            ui.separator();
            if ui.selectable_label(false, "New project…").clicked() {
                self.s.new_project = Some(Default::default());
            }
        });
        if let Some(p) = chosen {
            self.set_chat_project(p);
        }
        self.recent_projects_ui(ui);
        ui.add_space(2.0);
        ui.label(
            RichText::new(if current.is_some() {
                "Its instructions and files go with every answer."
            } else {
                "A project gives the chat its instructions, files and repository."
            })
            .small()
            .weak(),
        );
        ui.add_space(14.0);
    }

    /// The projects the person chatted in last, as buttons: one click starts the new chat in one
    /// (the chosen one again: without a project).
    fn recent_projects_ui(&mut self, ui: &mut Ui) {
        let recent = recent_projects(&self.s.projects);
        if recent.is_empty() {
            return;
        }
        ui.add_space(4.0);
        let mut chosen = None;
        let label = |p: &ProjectSummary| RichText::new(&p.name).size(13.0);
        // centred: the row is measured in a first pass, then drawn with the space before it
        let gap = ui.spacing().item_spacing.x;
        let width: f32 = recent
            .iter()
            .map(|p| {
                let text = egui::WidgetText::from(label(p)).into_galley(ui, Some(egui::TextWrapMode::Truncate), 180.0, egui::TextStyle::Button);
                text.size().x + 2.0 * ui.spacing().button_padding.x
            })
            .sum::<f32>()
            + gap * (recent.len().saturating_sub(1)) as f32;
        ui.horizontal_wrapped(|ui| {
            ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
            for p in &recent {
                let on = self.s.chat.project_id.as_deref() == Some(p.id.as_str());
                let hint = if on { "Start the chat without a project".to_string() } else { format!("Start the chat in {}", p.name) };
                let line = if on { theme::ACCENT } else { ui.visuals().window_stroke.color };
                let b = egui::Button::new(label(p)).selected(on).truncate().corner_radius(13.0).stroke(egui::Stroke::new(1.0, line));
                if ui.add(b).on_hover_text(hint).clicked() {
                    chosen = Some(if on { None } else { Some(p.id.clone()) });
                }
            }
        });
        if let Some(p) = chosen {
            self.set_chat_project(p);
        }
    }

    fn composer_ui(&mut self, ui: &mut Ui) {
        column(ui, |ui| {
            if let Some(notice) = self.s.me.as_ref().and_then(|m| m.notice.clone()).filter(|n| !n.trim().is_empty()) {
                ui.label(RichText::new(notice).small().weak());
            }
            if let Some(notice) = self.s.notice.clone() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().warn_fg_color, &notice);
                    // a notice about another chat leads there
                    let target = self.s.notice_chat.as_ref().filter(|(text, _)| *text == notice).map(|(_, id)| id.clone());
                    if let Some(id) = target.filter(|id| self.s.chat.id.as_deref() != Some(id.as_str()))
                        && ui.link("Open it").clicked()
                    {
                        self.s.notice = None;
                        self.s.notice_chat = None;
                        self.open_chat(&id);
                    }
                    if ui.small_button("×").clicked() {
                        self.s.notice = None;
                    }
                });
            }
            let busy = self.s.chat.streaming.is_some();
            let id = ui.make_persistent_id("message");
            // what is sent when the answer ends
            if !self.s.queued.is_empty() {
                let mut remove = None;
                let mut now = false;
                theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(match (self.s.held, self.s.held_why.as_deref()) {
                            (true, Some(why)) if why != "stopped" => format!("Not sent ({why}); waiting for you:"),
                            (true, _) => "Waiting to be sent (the answer was stopped):".to_string(),
                            _ => "Sent when the answer ends:".to_string(),
                        })
                        .small()
                        .weak(),
                    );
                    for (n, q) in self.s.queued.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("×").on_hover_text("Don't send this").clicked() {
                                remove = Some(n);
                            }
                            let text = if q.text.trim().is_empty() { format!("{} file(s)", q.files) } else { q.text.clone() };
                            ui.add(egui::Label::new(RichText::new(text).small()).truncate());
                        });
                    }
                    if !busy && ui.small_button("Send now").clicked() {
                        now = true;
                    }
                });
                if let Some(n) = remove {
                    self.unqueue(n);
                }
                if now {
                    self.send_queued(None);
                }
            }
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
                // the switches wrap; the buttons keep their place on the right
                let room = (ui.available_width() - if busy { 170.0 } else { 90.0 }).max(120.0);
                ui.allocate_ui_with_layout(egui::vec2(room, 0.0), Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| self.toggles_ui(ui));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if busy {
                        if ui.add(egui::Button::image_and_text(Icon::Stop.image(ui), "Stop")).clicked() {
                            self.stop();
                        }
                        let ready = !self.s.input.trim().is_empty();
                        let queue = ui.add_enabled(ready, egui::Button::new("Queue")).on_hover_text("Sent when the answer ends (Enter does the same)");
                        if (queue.clicked() || enter) && ready {
                            self.send();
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
        let web_changed =
            self.current_model().is_some_and(|m| m.web_search) && chip(ui, &mut self.s.web, Icon::Globe, "Web", "Let the model search the web", true);
        let mut changed = false;
        if !self.s.sources.is_empty() {
            let hint = format!("Let the model search your connected sources: {}", self.s.sources.join(", "));
            changed |= chip(ui, &mut self.s.knowledge, Icon::Search, "Knowledge", &hint, true);
        }
        if !self.s.mcp_servers.is_empty() {
            let hint = if model_tools {
                format!("Let the model use the tools of your services: {}", self.s.mcp_servers.join(", "))
            } else {
                "This model can't use tools".into()
            };
            let mut on = self.s.use_mcp && model_tools;
            if chip(ui, &mut on, Icon::Plug, "Tools", &hint, model_tools) {
                self.s.use_mcp = on;
                changed = true;
            }
        }
        if self.current_model().is_some_and(|m| m.reasoning) {
            let shown = self.s.effort.clone().unwrap_or_else(|| "Effort".into());
            egui::ComboBox::from_id_salt("effort")
                .selected_text(shown)
                .width(80.0)
                .show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut self.s.effort, None, "default").changed();
                    for e in EFFORTS {
                        changed |= ui.selectable_value(&mut self.s.effort, Some(e.to_string()), e).changed();
                    }
                })
                .response
                .on_hover_text("How hard the model thinks before it answers");
        }
        let cloud = self.s.policy.cloud && self.s.use_cloud;
        if cloud && self.s.cloud_envs.len() > 1 {
            let name = |id: &str| self.s.cloud_envs.iter().find(|(i, _)| i == id).map(|(_, n)| n.clone());
            let shown = name(&self.s.cloud_env).or_else(|| name(&self.s.default_env).map(|n| format!("{n} (default)"))).unwrap_or_else(|| "Environment".into());
            let envs = self.s.cloud_envs.clone();
            egui::ComboBox::from_id_salt("cloud-env")
                .selected_text(shown)
                .width(110.0)
                .show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut self.s.cloud_env, String::new(), "The default").changed();
                    for (id, n) in &envs {
                        changed |= ui.selectable_value(&mut self.s.cloud_env, id.clone(), n).changed();
                    }
                })
                .response
                .on_hover_text("The cloud environment this chat works in");
        }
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
                changed = true;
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
        if changed || web_changed {
            self.switches_changed();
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

/// ‹ 2 / 3 ›: the branches beside a message.
fn branches(ui: &mut Ui, nav: Option<(usize, Vec<String>)>, show: &mut Show) {
    let Some((at, ids)) = nav else { return };
    if ui.add_enabled(at > 0, egui::Button::new("‹").small()).on_hover_text("The version before").clicked() {
        show.acts.push(Act::Branch(ids[at - 1].clone()));
    }
    ui.label(RichText::new(format!("{} / {}", at + 1, ids.len())).small().weak());
    if ui.add_enabled(at + 1 < ids.len(), egui::Button::new("›").small()).on_hover_text("The version after").clicked() {
        show.acts.push(Act::Branch(ids[at + 1].clone()));
    }
}

/// An image of a message (an attachment, a made picture), or its name.
fn picture(ui: &mut Ui, f: &Value, show: &mut Show) {
    let (id, name) = (f["id"].as_str().unwrap_or_default(), f["name"].as_str().unwrap_or("file"));
    let media = f["mediaType"].as_str().unwrap_or_default();
    if id.is_empty() || !media.starts_with("image/") {
        let n = f["size"].as_u64().unwrap_or(0) as usize;
        ui.label(RichText::new(if n > 0 { format!("📎 {name} · {}", size(n)) } else { format!("📎 {name}") }).small().weak());
        return;
    }
    match show.pictures.get(id) {
        Some(Picture::Ready(uri)) => {
            let r = ui
                .add(egui::Image::new(uri.clone()).max_width(ui.available_width().min(420.0)).max_height(360.0).corner_radius(6.0).sense(egui::Sense::click()));
            r.on_hover_text(name);
        }
        Some(Picture::Failed(e)) => {
            ui.label(RichText::new(format!("📎 {name} ({e})")).small().weak());
        }
        Some(Picture::Loading) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(name).small().weak());
            });
        }
        None => {
            show.acts.push(Act::Picture(id.to_string()));
            ui.label(RichText::new(name).small().weak());
        }
    }
}

fn user_message(ui: &mut Ui, m: &Message, editing: Option<&mut String>, nav: Option<(usize, Vec<String>)>, idle: bool, show: &mut Show) {
    let width = ui.available_width();
    if let Some(text) = editing {
        theme::card(ui.visuals()).show(ui, |ui| {
            ui.set_width(width);
            ui.add(egui::TextEdit::multiline(text).desired_width(f32::INFINITY).desired_rows(3));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(idle && !text.trim().is_empty(), egui::Button::new("Send"))
                    .on_hover_text("Sends the edited message: a new version beside the old one")
                    .clicked()
                {
                    show.acts.push(Act::SendEdit);
                }
                if ui.button("Cancel").clicked() {
                    show.acts.push(Act::CancelEdit);
                }
            });
        });
        return;
    }
    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
        theme::card(ui.visuals()).show(ui, |ui| {
            ui.set_max_width(width * 0.8);
            ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                for p in m.parts.iter().filter(|p| p["type"] == "attachment") {
                    picture(ui, p, show);
                }
                if !m.content.is_empty() {
                    ui.add(egui::Label::new(&m.content).selectable(true));
                }
            });
        });
    });
    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
        if idle && ui.small_button("Edit").on_hover_text("Change the message and send it again (a new version)").clicked() {
            show.acts.push(Act::Edit(m.id.clone(), m.content.clone()));
        }
        if !m.content.is_empty() && ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(m.content.clone());
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| branches(ui, nav, show));
        });
    });
}

/// An answer. `files`: how many files it changed that can be put back; returns whether the
/// person asked for that.
#[allow(clippy::too_many_arguments)]
fn assistant_message(
    ui: &mut Ui,
    md: &mut markdown::Cache,
    m: &Message,
    live: bool,
    // the answer waits for a free place on the server: how many are ahead
    queued: Option<u64>,
    files: usize,
    may_undo: bool,
    nav: Option<(usize, Vec<String>)>,
    last: bool,
    show: &mut Show,
) {
    let id = egui::Id::new(("msg", &m.id));
    for (n, part) in m.parts.iter().enumerate() {
        part_ui(ui, id.with(n), part, live, show);
    }
    if !m.content.is_empty() {
        let blocks = md.get(&m.id, &m.content);
        markdown::show(ui, id, &blocks);
    }
    if live {
        if m.content.is_empty() && m.parts.iter().all(|p| p["status"] != "running") {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak(match queued {
                    Some(0) => "Waiting for a free place on the server…".to_string(),
                    Some(n) => format!("Waiting for a free place on the server ({n} ahead)…"),
                    None => "Thinking…".to_string(),
                });
            });
        } else {
            ui.spinner();
        }
        return;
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
        branches(ui, nav, show);
        ui.label(RichText::new(about.join(" · ")).small().weak());
        if !m.content.is_empty() && ui.small_button("Copy").on_hover_text("Copy the answer").clicked() {
            ui.ctx().copy_text(m.content.clone());
        }
        if may_undo && ui.small_button(if last { "Retry" } else { "Write again" }).on_hover_text("Writes this answer again: a new version beside it").clicked()
        {
            show.acts.push(Act::Regenerate(m.id.clone()));
        }
        if files > 0 {
            let label = if files == 1 { "Undo the file change".to_string() } else { format!("Undo {files} file changes") };
            let hint = "Puts the files this answer wrote or edited back as they were before it. What commands changed isn't covered.";
            if ui.add_enabled(may_undo, egui::Button::new(label).small()).on_hover_text(hint).clicked() {
                show.acts.push(Act::Undo(m.id.clone()));
            }
        }
    });
}

/// A file size as people read it.
fn size(bytes: usize) -> String {
    if bytes >= 1_000_000 { format!("{:.1} MB", bytes as f64 / 1e6) } else { format!("{} kB", bytes.div_ceil(1000)) }
}

pub fn thousands(n: i64) -> String {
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
fn part_ui(ui: &mut Ui, id: egui::Id, part: &Value, live: bool, show: &mut Show) {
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
                ui.vertical(|ui| tool_part(ui, id, part, live, show));
            });
        }
        "tool" => tool_part(ui, id, part, live, show),
        "agent" => {
            let status = text("status");
            let steps = part["steps"].as_u64().unwrap_or(0);
            // one with a chat of its own can be opened there
            let own_chat = text("chat");
            let kind = if text("agentType").is_empty() { String::new() } else { format!(" ({})", text("agentType")) };
            let about = match status {
                "background" => "runs in the background".to_string(),
                "running" if live => format!("working… {steps} steps"),
                "running" => "interrupted".to_string(),
                "done" => format!("{steps} steps"),
                "stopped" => "stopped".to_string(),
                _ => "failed".to_string(),
            };
            theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::CollapsingHeader::new(format!("Sub-agent{kind}: {} — {about}", text("description"))).id_salt(id).show(ui, |ui| {
                    if !own_chat.is_empty() && ui.link("Open its chat").on_hover_text("Read along, or write to the sub-agent").clicked() {
                        show.acts.push(Act::Open(own_chat.to_string()));
                    }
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
fn tool_part(ui: &mut Ui, id: egui::Id, part: &Value, live: bool, show: &mut Show) {
    let text = |key: &str| part[key].as_str().unwrap_or_default();
    let (tool, status) = (text("tool"), text("status"));
    let icon = match text("feature") {
        "code" | "bridge" => Icon::Terminal,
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
                let label = if matches!(tool, "run_command" | "bridge_ssh") { RichText::new(&summary).monospace() } else { RichText::new(&summary) };
                ui.add(egui::Label::new(label).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| match status {
                    "running" if running => {
                        ui.spinner();
                    }
                    "running" => {
                        ui.label(RichText::new("interrupted").small().weak());
                    }
                    "asking" => {
                        ui.label(RichText::new("waits for you").small().color(theme::WARN));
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
            if f["id"].is_string() {
                picture(ui, f, show);
            } else {
                ui.label(RichText::new(format!("Shown to the model: {}", f["name"].as_str().unwrap_or("file"))).small().weak());
            }
        }
        // a call of a server-side tool that the person allows or declines
        let asking = status == "asking";
        if asking {
            if !open && part["input"].as_object().is_some_and(|o| !o.is_empty()) {
                markdown::code_block(ui, id.with("ask"), "input", &serde_json::to_string_pretty(&part["input"]).unwrap_or_default());
            }
            ui.horizontal(|ui| {
                if ui.button("Allow").clicked() {
                    show.acts.push(Act::Decide(text("id").to_string(), true));
                }
                if ui.button("Decline").clicked() {
                    show.acts.push(Act::Decide(text("id").to_string(), false));
                }
            });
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

pub fn output_block(ui: &mut Ui, id: egui::Id, output: &str, follow: bool) {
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

/// Projects shown as buttons on a new chat.
const RECENT_PROJECTS: usize = 5;

/// The projects with the person's most recently active chats, newest first.
fn recent_projects(projects: &[ProjectSummary]) -> Vec<ProjectSummary> {
    let mut recent: Vec<ProjectSummary> = projects.iter().filter(|p| p.last_chat_at.is_some()).cloned().collect();
    recent.sort_by(|a, b| b.last_chat_at.cmp(&a.last_chat_at));
    recent.truncate(RECENT_PROJECTS);
    recent
}

#[cfg(test)]
mod recent_tests {
    use super::*;

    #[test]
    fn newest_first_without_unused() {
        let p = |id: &str, at: Option<&str>| ProjectSummary { id: id.into(), last_chat_at: at.map(Into::into), ..Default::default() };
        let list = [p("a", Some("2026-12-20T10:00:00Z")), p("b", None), p("c", Some("2026-12-20T12:00:00Z"))];
        let ids: Vec<String> = recent_projects(&list).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, ["c", "a"]);
        let many: Vec<ProjectSummary> = (0..8).map(|i| p(&i.to_string(), Some(&format!("2026-12-0{}T00:00:00Z", i + 1)))).collect();
        assert_eq!(recent_projects(&many).len(), RECENT_PROJECTS);
    }
}
