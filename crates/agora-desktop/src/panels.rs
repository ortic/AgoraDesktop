//! Around the conversation: signing in, the list of chats, what this computer does for the
//! model (project, browser, connectors), and the dialogs.

use agora_core::tools::Decision;
use egui::{Align, Layout, RichText, Ui};

use crate::app::{App, Connection, Container};
use crate::chat::diff_block;
use crate::chat_list::{self, Group};
use crate::icons::{Icon, IconSize, icon_button, icon_text_button};
use crate::theme;

/// The mark of chats that want attention: one waits for the person, is being answered, or has a new answer.
fn attention(ui: &Ui, waits: bool, answering: bool, unread: bool) -> RichText {
    if waits {
        RichText::new("●").color(theme::WARN)
    } else if answering {
        RichText::new("…").color(theme::SUCCESS)
    } else if unread {
        RichText::new("●").color(ui.visuals().hyperlink_color)
    } else {
        RichText::new("")
    }
}

/// A group's heading: whether it was clicked (to fold it), and whether its + was.
fn group_heading(
    ui: &mut Ui,
    group: &Group<'_>,
    agents: &std::collections::HashMap<&str, &[&agora_core::api::ChatSummary]>,
    folded: bool,
    waiting: &std::collections::HashSet<String>,
) -> (bool, bool) {
    let (mut toggle, mut add) = (false, false);
    ui.add_space(4.0);
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 22.0), Layout::right_to_left(Align::Center), |ui| {
        ui.label(RichText::new(group.chats.len().to_string()).small().weak());
        if group.project.is_some() {
            let hint = format!("New chat in {}", group.label);
            let plus = icon_button(ui, Icon::Plus, &hint);
            plus.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &hint));
            add = plus.clicked();
        }
        // folded: whether a chat in it, or an agent's under one, wants attention
        let under = |c: &agora_core::api::ChatSummary| agents.get(c.id.as_str()).copied().unwrap_or_default();
        let any = |f: &dyn Fn(&agora_core::api::ChatSummary) -> bool| folded && group.chats.iter().any(|c| f(c) || under(c).iter().any(|k| f(k)));
        let (waits, answering, unread) = (any(&|c| waiting.contains(&c.id)), any(&|c| c.answering), any(&|c| c.unread));
        if waits || answering || unread {
            ui.label(attention(ui, waits, answering, unread));
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let text = RichText::new(format!("{} {}", if folded { "⏵" } else { "⏷" }, group.label)).small().weak();
            let heading = ui.add(egui::Button::new(text).frame(false).truncate());
            toggle = heading.on_hover_text(if folded { "Unfold" } else { "Fold" }).clicked();
        });
    });
    (toggle, add)
}

impl App {
    // ---- signing in ----

    pub fn signin_ui(&mut self, ui: &mut Ui) {
        ui.add_space((ui.available_height() * 0.22).max(20.0));
        ui.vertical_centered(|ui| {
            ui.set_max_width(420.0);
            ui.add(Icon::Sparkle.sized(ui, IconSize::Large));
            ui.add_space(6.0);
            ui.label(RichText::new("Agora Desktop").heading());
            ui.add_space(2.0);
            ui.weak("Sign in to your organization's Agora.");
            ui.add_space(16.0);
            if let Some(pending) = self.s.signin.pending.clone() {
                ui.label("Confirm this code in the browser window that opened:");
                ui.add_space(8.0);
                ui.label(RichText::new(&pending.user_code).monospace().size(30.0).strong());
                ui.add_space(8.0);
                centered_row(ui, "signin-wait", |ui| {
                    ui.spinner();
                    ui.weak("Waiting for you to confirm…");
                });
                ui.add_space(8.0);
                centered_row(ui, "signin-actions", |ui| {
                    if ui.button("Open the page again").clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&pending.verify_url));
                    }
                    if ui.button("Copy the link").clicked() {
                        ui.ctx().copy_text(pending.verify_url.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        self.cancel_login();
                    }
                });
                return;
            }
            let field = ui.add_enabled(
                !self.s.signin.busy,
                egui::TextEdit::singleline(&mut self.s.signin.server)
                    .hint_text("agora.example.com")
                    .desired_width(320.0)
                    .margin(egui::Margin::symmetric(10, 7)),
            );
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(8.0);
            if self.s.signin.busy {
                ui.spinner();
            } else if ui.add(egui::Button::new("Sign in with your browser").min_size(egui::vec2(200.0, 32.0))).clicked() || enter {
                self.start_login();
            }
            if let Some(e) = &self.s.signin.error {
                ui.add_space(10.0);
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(18.0);
            ui.label(
                RichText::new("What this app may do on your computer is decided by your organization's administrators and shown to you after signing in.")
                    .small()
                    .weak(),
            );
        });
    }

    // ---- the chats ----

    pub fn chats_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if icon_text_button(ui, Icon::Plus, "New chat").clicked() {
                self.new_chat();
            }
        });
        ui.add_space(4.0);
        // projects on the server: the chats shown, and where new chats go
        if self.s.projects_known {
            let current = self.s.projects.iter().find(|p| p.id == self.s.project).map(|p| p.name.clone()).unwrap_or_else(|| "All chats".to_string());
            let mut chosen = None;
            let combo = egui::ComboBox::from_id_salt("project").selected_text(current).width(ui.available_width()).truncate().show_ui(ui, |ui| {
                if ui.selectable_label(self.s.project.is_empty(), "All chats").clicked() {
                    chosen = Some(String::new());
                }
                ui.separator();
                for p in &self.s.projects {
                    let label = if p.mine { p.name.clone() } else { format!("{} · {}", p.name, p.owner) };
                    let row = ui.selectable_label(p.id == self.s.project, label);
                    let row = if p.description.is_empty() { row } else { row.on_hover_text(&p.description) };
                    if row.clicked() {
                        chosen = Some(p.id.clone());
                    }
                }
                if !self.s.projects.is_empty() {
                    ui.separator();
                }
                if ui.selectable_label(false, "New project…").clicked() {
                    self.s.new_project = Some(Default::default());
                }
            });
            let hint = "A project's chats are answered with its instructions and files. New chats go into the project chosen here; \
                        the folder open with a project is opened again when you choose it. Sharing a project and changing it \
                        happens in the web app.";
            if combo.response.on_hover_text(hint).clicked() {
                self.load_projects();
            }
            if let Some(id) = chosen {
                self.choose_project(&id);
            }
            ui.add_space(4.0);
        }
        let mut search_changed = false;
        let mut grouping_changed = false;
        ui.horizontal(|ui| {
            let filters = [
                ("", "All"),
                ("unread", "Unread & active"),
                ("pinned", "Pinned"),
                ("scheduled", "Scheduled"),
                ("waiting", "Waiting for you"),
                ("answering", "Being written"),
            ];
            let shown = filters.iter().find(|(k, _)| *k == self.s.chat_filter).map(|(_, l)| *l).unwrap_or("All");
            let search = ui.add(egui::TextEdit::singleline(&mut self.s.search).hint_text("Search chats").desired_width(ui.available_width() - 34.0));
            search_changed = search.changed();
            ui.menu_button(if self.s.chat_filter.is_empty() { "≡" } else { "≡•" }, |ui| {
                ui.label(RichText::new("Show").small().weak());
                for (k, l) in filters {
                    if ui.selectable_label(self.s.chat_filter == k, l).clicked() {
                        self.s.chat_filter = k.to_string();
                        ui.close();
                    }
                }
                ui.separator();
                ui.label(RichText::new("Group by").small().weak());
                for (k, l) in chat_list::GROUPINGS {
                    if ui.selectable_label(self.s.chat_group == k, l).clicked() {
                        self.s.chat_group = k.to_string();
                        grouping_changed = true;
                        ui.close();
                    }
                }
                if !self.s.chat_folded.is_empty() {
                    ui.separator();
                    if ui.button("Unfold all groups").clicked() {
                        self.s.chat_folded.clear();
                        grouping_changed = true;
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text(format!("Filter and group the chats (shown: {shown})"));
        });
        if grouping_changed {
            self.save_config();
        }
        if search_changed {
            self.load_chats();
        }
        ui.add_space(6.0);
        egui::Panel::bottom("account").frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 6))).show(ui, |ui| self.account_ui(ui));
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if self.s.chats.is_empty() {
                    ui.weak(if !self.s.search.trim().is_empty() {
                        "Nothing found."
                    } else if self.s.project.is_empty() {
                        "No chats yet."
                    } else {
                        "No chats in this project yet."
                    });
                }
                let mut open = None;
                let mut delete = None;
                let mut pin = None;
                let mut rename = None;
                let mut fold = None;
                let mut new_in = None;
                let current = self.s.chat.id.clone();
                let all = self.s.project.is_empty();
                let filter = self.s.chat_filter.clone();
                let searching = !self.s.search.trim().is_empty();
                // (the chats of sub-agents sit under the chat that started them)
                let view = chat_list::View { filter: &filter, waiting: &self.s.waiting, open: current.as_deref(), searching };
                let entries = chat_list::entries(&self.s.chats, &view);
                let chats: Vec<&agora_core::api::ChatSummary> = entries.iter().map(|e| e.chat).collect();
                let agents: std::collections::HashMap<&str, &[&agora_core::api::ChatSummary]> =
                    entries.iter().map(|e| (e.chat.id.as_str(), e.agents.as_slice())).collect();
                if chats.is_empty() && !self.s.chats.is_empty() {
                    ui.weak("No chats match the filter.");
                }
                // the chats of one project: only the days tell them apart
                let by = if !all && self.s.chat_group == "project" { "" } else { self.s.chat_group.as_str() };
                for group in chat_list::group(&chats, by, chrono::Local::now().date_naive()) {
                    if !group.label.is_empty() {
                        // (a search shows all it finds)
                        let folded = !searching && self.s.chat_folded.contains(&group.key);
                        let (toggle, add) = group_heading(ui, &group, &agents, folded, &self.s.waiting);
                        if toggle && !searching {
                            fold = Some(group.key.clone());
                        }
                        if add {
                            new_in = group.project.clone();
                        }
                        if folded {
                            continue;
                        }
                    }
                    for top in group.chats {
                        let under = agents.get(top.id.as_str()).copied().unwrap_or_default();
                        for (c, sub) in std::iter::once((top, false)).chain(under.iter().map(|k| (*k, true))) {
                            let selected = current.as_deref() == Some(c.id.as_str());
                            let title = if c.pinned && !sub { format!("★ {}", c.title) } else { c.title.clone() };
                            let waits = self.s.waiting.contains(&c.id);
                            let mark = if waits || c.answering || (c.unread && !selected) {
                                attention(ui, waits, c.answering, c.unread)
                            } else if c.schedule.as_ref().is_some_and(|s| s.is_object()) {
                                RichText::new("⏰").weak()
                            } else {
                                RichText::new("")
                            };
                            let text = if c.unread && !selected { RichText::new(title).strong() } else { RichText::new(title) };
                            let button = egui::Button::selectable(selected, text).truncate().right_text(mark);
                            let row = if sub {
                                // a sub-agent's chat, set in under the chat that started it
                                ui.horizontal(|ui| {
                                    ui.add_space(14.0);
                                    ui.add_sized([ui.available_width(), 24.0], button)
                                })
                                .inner
                            } else {
                                ui.add_sized([ui.available_width(), 26.0], button)
                            };
                            let row = if waits {
                                row.on_hover_text("Waits for you to allow a tool call")
                            } else if c.answering {
                                row.on_hover_text("An answer is being written")
                            } else if sub {
                                row.on_hover_text("A sub-agent of the chat above")
                            } else {
                                row
                            };
                            // among the chats of all projects, which project one belongs to
                            let row = match c.project.as_deref().filter(|_| all && by != "project" && !sub) {
                                Some(p) => row.on_hover_text(format!("In the project {p}")),
                                None => row,
                            };
                            if row.clicked() {
                                open = Some(c.id.clone());
                            }
                            row.context_menu(|ui| {
                                if ui.button("Rename…").clicked() {
                                    rename = Some((c.id.clone(), c.title.clone()));
                                    ui.close();
                                }
                                if !sub && ui.button(if c.pinned { "Unpin" } else { "Pin" }).clicked() {
                                    pin = Some(c.id.clone());
                                    ui.close();
                                }
                                if ui.button("Delete").clicked() {
                                    delete = Some((c.id.clone(), c.title.clone()));
                                    ui.close();
                                }
                            });
                        }
                    }
                }
                if let Some(key) = fold {
                    match self.s.chat_folded.iter().position(|k| *k == key) {
                        Some(i) => drop(self.s.chat_folded.remove(i)),
                        None => self.s.chat_folded.push(key),
                    }
                    self.save_config();
                }
                if let Some(project) = new_in {
                    self.new_chat_in(&project);
                }
                if let Some(id) = open {
                    self.open_chat(&id);
                }
                if delete.is_some() {
                    self.s.confirm_delete = delete;
                }
                if let Some(id) = pin {
                    if self.s.chat.id.as_deref() == Some(id.as_str()) {
                        self.s.chat.pinned = !self.s.chat.pinned;
                    }
                    self.toggle_pin(&id);
                }
                if rename.is_some() {
                    self.s.rename = rename;
                }
            });
        });
    }

    fn account_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add(Icon::User.mono(ui.visuals().weak_text_color()));
            let name = self.s.me.as_ref().and_then(|m| m.user.as_ref()).map(|u| u.name.clone()).unwrap_or_default();
            ui.add(egui::Label::new(name).truncate());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, Icon::Settings, "Settings of this app").clicked() {
                    self.s.settings_open = true;
                    if self.s.policy.share_models {
                        self.load_ollama_models();
                    }
                    if agora_core::tools::wsl::available() {
                        self.load_wsl_distros();
                    }
                }
                if icon_button(ui, Icon::User, "Your account: usage, projects, cloud environments, services, devices, API tokens").clicked() {
                    self.open_account(crate::account::Page::Usage);
                }
            });
        });
    }

    // ---- this computer ----

    pub fn computer_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("This computer").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (color, text, hint) = match &self.s.connection {
                    Connection::Online => (theme::SUCCESS, "connected", format!("Connected to {}", self.s.server)),
                    Connection::Connecting => (theme::WARN, "connecting…", format!("Connecting to {}", self.s.server)),
                    Connection::Offline(reason) => (theme::DANGER, "offline", format!("No connection to {} ({reason}). Trying again.", self.s.server)),
                };
                ui.label(RichText::new(text).small().color(color)).on_hover_text(hint);
            });
        });
        ui.label(RichText::new("What the model may use here, as your organization allows.").small().weak());
        ui.add_space(6.0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            self.project_ui(ui);
            ui.add_space(6.0);
            self.browser_ui(ui);
            ui.add_space(6.0);
            self.connectors_ui(ui);
            ui.add_space(6.0);
            if self.s.policy.bridge.is_some() {
                self.bridge_ui(ui);
                ui.add_space(6.0);
            }
            self.activity_ui(ui);
        });
    }

    fn project_ui(&mut self, ui: &mut Ui) {
        section(ui, Icon::Terminal, "Project", |ui| {
            let Some(code) = self.s.policy.code.clone() else {
                ui.label(RichText::new("Code development isn't enabled for your account.").small().weak());
                return;
            };
            match self.s.workspace.clone() {
                Some(ws) => {
                    ui.label(RichText::new(&ws.name).strong()).on_hover_text(&self.s.workspace_path);
                    ui.label(RichText::new(&self.s.workspace_path).small().weak());
                    ui.horizontal(|ui| {
                        ui.add(Icon::Container.image(ui));
                        ui.add(egui::Label::new(RichText::new(&ws.image).small().monospace()).truncate())
                            .on_hover_text("The dev container's image: from the project's devcontainer.json, or your organization's default");
                    });
                    let (color, text) = match &self.s.container {
                        Container::Running => (theme::SUCCESS, "Container running".to_string()),
                        Container::Starting => (theme::WARN, "Container starting…".to_string()),
                        Container::Stopped => (ui.visuals().weak_text_color(), "Container stopped".to_string()),
                        Container::Unknown => (ui.visuals().weak_text_color(), "Container starts when the model first needs it".to_string()),
                        Container::Failed(e) => (ui.visuals().error_fg_color, e.clone()),
                    };
                    ui.label(RichText::new(text).small().color(color));
                    for line in &self.s.container_log {
                        ui.add(egui::Label::new(RichText::new(line).small().weak()).truncate());
                    }
                    ui.horizontal_wrapped(|ui| {
                        if matches!(self.s.container, Container::Running) {
                            if ui.small_button("Stop").clicked() {
                                self.stop_container(false);
                            }
                        } else if ui.add_enabled(self.s.container != Container::Starting, egui::Button::new("Start").small()).clicked() {
                            self.start_container();
                        }
                        if ui
                            .small_button("Reset")
                            .on_hover_text("Remove the container; it is created again from the image. The project folder isn't touched.")
                            .clicked()
                        {
                            self.stop_container(true);
                        }
                        if ui.small_button("Close").on_hover_text("Close the project").clicked() {
                            self.close_workspace();
                        }
                    });
                }
                None => {
                    if let Some(e) = &self.s.workspace_error {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    } else {
                        ui.label(RichText::new("Open a project folder to let the model work on its code. It runs in a dev container: the model sees that folder and nothing else of this computer.").small().weak());
                    }
                }
            }
            ui.horizontal(|ui| {
                if icon_text_button(ui, Icon::FolderOpen, "Open folder…").clicked() {
                    self.pick_folder();
                }
                let recent: Vec<String> =
                    self.s.recent_workspaces.iter().filter(|p| **p != self.s.workspace_path || self.s.workspace.is_none()).cloned().collect();
                if !recent.is_empty() {
                    ui.menu_button("Recent", |ui| {
                        for path in recent {
                            let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                            if ui.button(name).on_hover_text(&path).clicked() {
                                self.open_workspace(&path);
                                ui.close();
                            }
                        }
                    });
                }
            });
            let mut rules: Vec<String> = Vec::new();
            rules.push(if code.approval == "auto" { "changes and commands run without asking".into() } else { "you confirm changes and commands".into() });
            rules.push(if code.network { "containers have network access".into() } else { "containers have no network access".into() });
            if code.images.iter().any(|i| !i.trim().is_empty()) {
                rules.push(format!("images: {}", code.images.join(", ")));
            }
            ui.label(RichText::new(format!("Your organization: {}.", rules.join("; "))).small().weak());
        });
    }

    fn browser_ui(&mut self, ui: &mut Ui) {
        section(ui, Icon::Globe, "Browser", |ui| {
            let Some(b) = self.s.policy.browser.clone() else {
                ui.label(RichText::new("Browser automation isn't enabled for your account.").small().weak());
                return;
            };
            ui.label(
                RichText::new(
                    "The model drives a browser window of its own, not your everyday browser: it has no access to your saved passwords or open tabs.",
                )
                .small()
                .weak(),
            );
            let mut rules: Vec<String> = Vec::new();
            rules.push(if b.approval == "auto" { "clicks and typing happen without asking".into() } else { "you confirm clicks and typing".into() });
            if b.allowed_domains.iter().any(|d| !d.trim().is_empty()) {
                rules.push(format!("only {}", b.allowed_domains.join(", ")));
            }
            if !b.blocked_domains.is_empty() {
                rules.push(format!("never {}", b.blocked_domains.join(", ")));
            }
            ui.label(RichText::new(format!("Your organization: {}.", rules.join("; "))).small().weak());
        });
    }

    fn connectors_ui(&mut self, ui: &mut Ui) {
        section(ui, Icon::Plug, "Local connectors", |ui| {
            if self.s.policy.connectors.is_empty() {
                ui.label(RichText::new("Your organization hasn't set up local connectors for you.").small().weak());
                return;
            }
            let mut restart = None;
            for c in &self.s.policy.connectors {
                let state = self.s.connectors.iter().find(|s| s.id == c.id);
                ui.horizontal(|ui| {
                    let (color, hint) = match state {
                        Some(s) if s.status == "ready" => (theme::SUCCESS, format!("Running, {} tools", s.tools)),
                        Some(s) if s.status == "failed" => (theme::DANGER, s.error.clone().unwrap_or_default()),
                        _ => (theme::WARN, "Starting…".to_string()),
                    };
                    ui.label(RichText::new("●").color(color)).on_hover_text(&hint);
                    ui.add(egui::Label::new(&c.name).truncate()).on_hover_text(c.description.clone().unwrap_or_default());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if state.is_some_and(|s| s.status == "failed") && icon_button(ui, Icon::Refresh, "Start it again").clicked() {
                            restart = Some(c.id.clone());
                        }
                        if let Some(s) = state.filter(|s| s.status == "ready") {
                            ui.label(RichText::new(format!("{} tools", s.tools)).small().weak());
                        }
                    });
                });
                if let Some(e) = state.and_then(|s| s.error.as_ref()) {
                    ui.label(RichText::new(e).small().color(ui.visuals().error_fg_color));
                }
            }
            if let Some(id) = restart {
                self.restart_connector(&id);
            }
        });
    }

    fn activity_ui(&mut self, ui: &mut Ui) {
        if self.s.activity.is_empty() {
            return;
        }
        section(ui, Icon::History, "Done on this computer", |ui| {
            for a in self.s.activity.iter().take(12) {
                ui.horizontal(|ui| {
                    let icon = match a.feature.as_str() {
                        "code" | "bridge" => Icon::Terminal,
                        "browser" => Icon::Globe,
                        _ => Icon::Plug,
                    };
                    ui.add(icon.mono(ui.visuals().weak_text_color()));
                    let color = match a.status.as_str() {
                        "ok" | "running" => ui.visuals().text_color(),
                        "denied" => theme::WARN,
                        _ => ui.visuals().error_fg_color,
                    };
                    ui.add(egui::Label::new(RichText::new(&a.summary).small().color(color)).truncate()).on_hover_text(format!("{} ({})", a.summary, a.status));
                });
            }
            ui.label(RichText::new("Recorded for your organization, like the conversations.").small().weak());
        });
    }

    // ---- dialogs ----

    pub fn dialogs_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if let Some((request, _)) = self.s.approvals.front().cloned() {
            let more = self.s.approvals.len() - 1;
            let mut decision = None;
            egui::Modal::new(egui::Id::new("approval")).show(&ctx, |ui| {
                ui.set_width(560.0);
                ui.horizontal(|ui| {
                    let icon = match request.feature.as_str() {
                        "code" | "bridge" => Icon::Terminal,
                        "browser" => Icon::Globe,
                        _ => Icon::Plug,
                    };
                    ui.add(icon.sized(ui, IconSize::Large));
                    // (the bridge is asked for by chats of the web app too)
                    let chat = self.s.chats.iter().find(|c| c.id == request.chat_id && self.s.chat.id.as_deref() != Some(&c.id));
                    let from = chat.map(|c| format!(" (in “{}”)", c.title)).unwrap_or_default();
                    ui.add(egui::Label::new(RichText::new(format!("The model wants to{from}")).weak()).truncate());
                });
                ui.label(RichText::new(&request.title).strong().size(16.0));
                ui.add_space(6.0);
                if request.tool == "edit_file" {
                    diff_block(ui, egui::Id::new("approval-diff"), &request.detail);
                } else if !request.detail.trim().is_empty() {
                    theme::code_frame(ui.visuals()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        // wrapped: all of what is allowed is to be seen without scrolling sideways
                        egui::ScrollArea::vertical().id_salt("approval-detail").max_height(300.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(&request.detail).monospace()).wrap());
                        });
                    });
                }
                if more > 0 {
                    ui.label(RichText::new(format!("{more} more waiting")).small().weak());
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Allow").clicked() {
                        decision = Some(Decision::Allow);
                    }
                    let what = match request.tool.as_str() {
                        "run_command" => "commands",
                        "bridge_ssh" => "commands on this host",
                        "write_file" | "edit_file" => "this kind of change",
                        _ => "this",
                    };
                    if ui.button(format!("Allow {what} in this chat")).on_hover_text("Don't ask again for this tool until the chat ends").clicked() {
                        decision = Some(Decision::AllowInChat);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Decline").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            decision = Some(Decision::Deny);
                        }
                    });
                });
            });
            if let Some(d) = decision {
                self.decide(d);
            }
            return;
        }
        if self.s.help_open {
            let mut close = false;
            egui::Modal::new(egui::Id::new("commands-help")).show(&ctx, |ui| {
                ui.set_width(520.0);
                ui.label(RichText::new("Commands").strong());
                ui.weak("Type / and a name in the message box. What follows the name is given to the command.");
                ui.add_space(6.0);
                egui::ScrollArea::vertical().id_salt("commands-help-list").max_height(340.0).show(ui, |ui| {
                    egui::Grid::new("commands-grid").num_columns(3).spacing([14.0, 5.0]).show(ui, |ui| {
                        for c in &self.s.commands {
                            ui.label(RichText::new(format!("/{}", c.name)).monospace());
                            ui.label(&c.description);
                            ui.label(RichText::new(c.source.label()).small().weak());
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.weak(if self.s.policy.general.file_commands {
                    "Your own: Markdown files in .agora/commands of a project, or in the commands folder of the app's settings. $ARGUMENTS in the text stands for what you type after the name."
                } else {
                    "Your organization provides the commands; commands from files are turned off."
                });
                ui.add_space(8.0);
                if ui.button("Close").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
            if close {
                self.s.help_open = false;
            }
        }
        if let Some((message, paths)) = self.s.confirm_undo.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::new("undo-changes")).show(&ctx, |ui| {
                ui.set_width(420.0);
                ui.label(RichText::new("Undo the file changes from this answer on?").strong());
                ui.weak("These files go back to what they held before the answer. Changes you made to them yourself since then are lost; what commands changed stays.");
                ui.add_space(6.0);
                egui::ScrollArea::vertical().id_salt("undo-files").max_height(220.0).show(ui, |ui| {
                    for p in &paths {
                        ui.label(RichText::new(p).monospace());
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Undo").clicked() {
                        self.undo(&message);
                        close = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if close {
                self.s.confirm_undo = None;
            }
        }
        if self.s.new_project.is_some() {
            let (mut create, mut close, mut pick) = (false, false, false);
            let folder = self.s.workspace.as_ref().map(|w| w.name.clone());
            let p = self.s.new_project.as_mut().expect("checked");
            egui::Modal::new(egui::Id::new("new-project")).show(&ctx, |ui| {
                ui.set_width(460.0);
                ui.label(RichText::new("New project").heading());
                ui.weak("Chats that belong together. The model gets the project's instructions and files with every message in it.");
                ui.add_space(8.0);
                ui.label("Name");
                let name = ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(f32::INFINITY).char_limit(120));
                if p.name.is_empty() && p.files.is_empty() && !p.busy {
                    name.request_focus();
                }
                ui.add_space(4.0);
                ui.label("What it is for (optional)");
                ui.add(egui::TextEdit::singleline(&mut p.description).desired_width(f32::INFINITY).char_limit(500));
                ui.add_space(4.0);
                ui.label("Instructions (optional)");
                ui.add(
                    egui::TextEdit::multiline(&mut p.instructions)
                        .desired_width(f32::INFINITY)
                        .desired_rows(5)
                        .hint_text("What the model should know and do in every chat of this project"),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Files (optional)");
                    if ui
                        .small_button("Add…")
                        .on_hover_text("Text files of any kind, images and PDFs. The model gets all of them with every message.")
                        .clicked()
                    {
                        pick = true;
                    }
                });
                let mut remove = None;
                for (i, f) in p.files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        ui.label(RichText::new(name).small()).on_hover_text(f.display().to_string());
                        if ui.small_button("×").on_hover_text("Don't add this file").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    p.files.remove(i);
                }
                if let Some(folder) = &folder {
                    ui.add_space(4.0);
                    ui.weak(format!("The open folder ({folder}) will go with this project on this computer."));
                }
                if let Some(e) = &p.error {
                    ui.add_space(4.0);
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ready = !p.name.trim().is_empty() && !p.busy;
                    if ui.add_enabled(ready, egui::Button::new(if p.busy { "Creating…" } else { "Create" })).clicked() {
                        create = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if pick {
                self.pick_project_files();
            }
            if create {
                self.create_project();
            }
            if close {
                self.s.new_project = None;
            }
        }
        if let Some((id, mut title)) = self.s.rename.clone() {
            let (mut close, mut save) = (false, false);
            egui::Modal::new(egui::Id::new("rename-chat")).show(&ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new("Rename the chat").strong());
                let field = ui.add(egui::TextEdit::singleline(&mut title).desired_width(f32::INFINITY).char_limit(200));
                field.request_focus();
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    save = true;
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!title.trim().is_empty(), egui::Button::new("Save")).clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if save && !title.trim().is_empty() {
                let t = title.trim().to_string();
                if self.s.chat.id.as_deref() == Some(id.as_str()) {
                    self.s.chat.title = t.clone();
                }
                if let Some(c) = self.s.chats.iter_mut().find(|c| c.id == id) {
                    c.title = t.clone();
                }
                self.update_chat(&id, serde_json::json!({ "title": t }));
                close = true;
            }
            self.s.rename = if close { None } else { Some((id, title)) };
        }
        if let Some(mut text) = self.s.instructions.clone() {
            let (mut close, mut save) = (false, false);
            egui::Modal::new(egui::Id::new("chat-instructions")).show(&ctx, |ui| {
                ui.set_width(520.0);
                ui.label(RichText::new("Instructions for this chat").strong());
                ui.weak("What the model should know and do in this chat, besides the project's and your organization's instructions.");
                ui.add(egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).desired_rows(8));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if save {
                self.s.chat.system_prompt = text.clone();
                if let Some(id) = self.s.chat.id.clone() {
                    self.update_chat(&id, serde_json::json!({ "systemPrompt": text }));
                }
                close = true;
            }
            self.s.instructions = if close { None } else { Some(text) };
        }
        if let Some((id, title)) = self.s.confirm_delete.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::new("delete-chat")).show(&ctx, |ui| {
                ui.set_width(380.0);
                ui.label(RichText::new(format!("Delete “{title}”?")).strong());
                ui.weak("It disappears from your chats. Your organization may keep it for its retention period.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        self.delete_chat(&id);
                        close = true;
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if close {
                self.s.confirm_delete = None;
            }
        }
        if self.s.settings_open {
            let mut close = false;
            let mut sign_out = false;
            let mut changed = false;
            let modal = egui::Modal::new(egui::Id::new("settings")).show(&ctx, |ui| {
                ui.set_width(460.0);
                ui.label(RichText::new("Settings").heading());
                ui.add_space(6.0);
                // the title and the buttons stay; what is between scrolls in a small window
                let max_height = (ctx.content_rect().height() - 220.0).max(120.0);
                // a bar that shows there is more (the floating one appears only under the mouse)
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                ui.spacing_mut().scroll.bar_width = 8.0;
                egui::ScrollArea::vertical().id_salt("settings-scroll").max_height(max_height).show(ui, |ui| {
                    let me = self.s.me.as_ref().and_then(|m| m.user.clone()).unwrap_or_default();
                    ui.label(format!("{} {}", me.name, me.email.map(|e| format!("({e})")).unwrap_or_default()));
                    ui.horizontal(|ui| {
                        ui.weak(&self.s.server);
                        if ui.link("Open in the browser").clicked() {
                            self.open_in_browser("/");
                        }
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label("Appearance");
                        for (value, label) in [("", "System"), ("light", "Light"), ("dark", "Dark")] {
                            changed |= ui.selectable_value(&mut self.s.theme, value.to_string(), label).changed();
                        }
                    });
                    ui.add_space(6.0);
                    ui.label("Browser for automation");
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.s.browser_path)
                                .hint_text("Chrome, Edge or Chromium, whichever is installed")
                                .desired_width(f32::INFINITY),
                        )
                        .on_hover_text("Path of the browser's program, if the app shouldn't pick one")
                        .lost_focus();
                    changed |= ui.checkbox(&mut self.s.browser_headless, "Without a window (you won't see what the model does in it)").changed();
                    if agora_core::tools::wsl::available() {
                        ui.add_space(6.0);
                        ui.label("Windows Subsystem for Linux");
                        changed |= ui
                            .checkbox(&mut self.s.wsl, "Run dev containers inside WSL")
                            .on_hover_text(
                                "Uses the Docker installed in your WSL distribution instead of one on Windows, so Docker Desktop isn't needed. \
                             Project folders can be on Windows drives or inside WSL (\\\\wsl.localhost\\…); inside WSL is much faster.",
                            )
                            .changed();
                        if self.s.wsl {
                            ui.indent("wsl", |ui| {
                                match &self.s.wsl_distros {
                                    Some(Ok(list)) => {
                                        let shown =
                                            if self.s.wsl_distro.is_empty() { format!("WSL's default ({})", list[0]) } else { self.s.wsl_distro.clone() };
                                        ui.horizontal(|ui| {
                                            ui.label("Distribution");
                                            egui::ComboBox::from_id_salt("wsl-distro").selected_text(shown).show_ui(ui, |ui| {
                                                changed |= ui
                                                    .selectable_value(&mut self.s.wsl_distro, String::new(), format!("WSL's default ({})", list[0]))
                                                    .changed();
                                                for d in list {
                                                    changed |= ui.selectable_value(&mut self.s.wsl_distro, d.clone(), d).changed();
                                                }
                                            });
                                        });
                                    }
                                    Some(Err(e)) if agora_core::ollama_server::is_not_installed(e) && self.s.shared_models.is_empty() => {
                                        // nothing is missed: information, not an error
                                        ui.label(RichText::new(e).weak());
                                    }
                                    Some(Err(e)) => {
                                        ui.colored_label(ui.visuals().error_fg_color, e.lines().next().unwrap_or_default());
                                    }
                                    None => {
                                        ui.weak("Looking for distributions…");
                                    }
                                }
                                changed |= ui
                                    .checkbox(&mut self.s.wsl_connectors, "Start local connectors inside WSL too")
                                    .on_hover_text("Their commands (npx, uvx, …) must be installed in the distribution. The browser always runs on Windows.")
                                    .changed();
                            });
                        }
                    }
                    if self.s.policy.share_models {
                        ui.add_space(6.0);
                        ui.label("Share models of Ollama on this computer");
                        ui.label(
                            RichText::new(
                                "Everyone on your Agora server can choose the models you tick. They answer while this app is connected; \
                             what people send them is processed on this computer.",
                            )
                            .small()
                            .weak(),
                        );
                        ui.horizontal(|ui| {
                            let look = ui.button("Look again").on_hover_text("Asks Ollama for its models again");
                            let edited = ui
                                .add(egui::TextEdit::singleline(&mut self.s.ollama_url).hint_text(agora_core::ollama::DEFAULT_URL).desired_width(f32::INFINITY))
                                .on_hover_text("Where Ollama listens, if not at the usual place")
                                .lost_focus();
                            if look.clicked() || (edited && self.s.ollama_url != self.s.ollama_asked) {
                                changed |= edited;
                                self.load_ollama_models();
                            }
                        });
                        changed |= self.ollama_row(ui);
                        match &self.s.ollama_models {
                            Some(Ok(list)) if list.is_empty() => {
                                ui.weak("Ollama has no models yet: ollama pull <model>");
                            }
                            Some(Ok(list)) => {
                                egui::ScrollArea::vertical().id_salt("ollama-models").max_height(150.0).show(ui, |ui| {
                                    for m in list {
                                        let mut on = self.s.shared_models.contains(&m.model);
                                        let full = self.s.shared_models.len() >= agora_core::ollama::MAX_SHARED;
                                        let about = [
                                            Some(agora_core::ollama::size_text(m.size)),
                                            m.vision.then(|| "reads images".to_string()),
                                            (!m.tools).then(|| "no tools".to_string()),
                                        ]
                                        .into_iter()
                                        .flatten()
                                        .collect::<Vec<_>>()
                                        .join(", ");
                                        ui.horizontal(|ui| {
                                            if ui.add_enabled(on || !full, egui::Checkbox::new(&mut on, &m.model)).changed() {
                                                self.s.shared_models.retain(|n| n != &m.model);
                                                if on {
                                                    self.s.shared_models.push(m.model.clone());
                                                }
                                                changed = true;
                                            }
                                            ui.weak(about);
                                        });
                                    }
                                });
                                // chosen once, removed from Ollama since: still listed, so it can be unticked
                                let gone: Vec<String> = self.s.shared_models.iter().filter(|n| !list.iter().any(|m| &m.model == *n)).cloned().collect();
                                for name in gone {
                                    let mut on = true;
                                    if ui.checkbox(&mut on, format!("{name} (not in Ollama any more)")).changed() {
                                        self.s.shared_models.retain(|n| n != &name);
                                        changed = true;
                                    }
                                }
                                if self.s.serving > 0 {
                                    ui.weak(format!(
                                        "Answering {} right now",
                                        if self.s.serving == 1 { "one request".to_string() } else { format!("{} requests", self.s.serving) }
                                    ));
                                }
                            }
                            Some(Err(e)) => {
                                ui.colored_label(ui.visuals().error_fg_color, e);
                                if !self.s.shared_models.is_empty() {
                                    ui.weak(format!("Shared once it runs: {}", self.s.shared_models.join(", ")));
                                }
                            }
                            None => {
                                ui.weak("Asking Ollama…");
                            }
                        }
                    }
                    changed |= self.local_servers_ui(ui);
                });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_text_button(ui, Icon::SignOut, "Sign out").on_hover_text("Signs this computer out of Agora").clicked() {
                            sign_out = true;
                        }
                    });
                });
                ui.add_space(4.0);
                self.update_row(ui, &mut changed);
            });
            if changed {
                self.apply_settings();
            }
            if sign_out {
                self.sign_out(true, None);
            } else if close || modal.should_close() {
                self.s.settings_open = false;
                self.s.server_form = None;
                self.apply_settings();
            }
            self.server_form_ui(&ctx);
        }
    }
}

impl App {
    /// The version of the app in the settings, and updating it.
    fn update_row(&mut self, ui: &mut Ui, changed: &mut bool) {
        use crate::app::UpdateState;
        let (mut check, mut install, mut restart) = (false, false, false);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("Agora Desktop {}", env!("CARGO_PKG_VERSION"))).small().weak());
            match &self.s.update {
                UpdateState::Unknown => check = ui.small_button("Check for updates").clicked(),
                UpdateState::Checking => {
                    ui.spinner();
                    ui.weak("Looking for updates…");
                }
                UpdateState::Latest => {
                    ui.weak("— the newest version");
                    check = ui.small_button("Check again").clicked();
                }
                UpdateState::Available(r) => {
                    if r.zip.is_some() {
                        install = ui.button(format!("Update to {}", r.version)).on_hover_text("Downloads it and puts it in place of this version").clicked();
                    } else {
                        ui.label(format!("{} is available", r.version));
                    }
                    ui.hyperlink_to("What's new", &r.page);
                }
                UpdateState::Downloading(done, size) => {
                    let part = if *size > 0 { *done as f32 / *size as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(part).desired_width(160.0).show_percentage().text("Downloading"));
                }
                UpdateState::Installed(version, _) => {
                    ui.weak(format!("— {version} is installed"));
                    restart = ui.button("Restart now").on_hover_text("Closes the app and starts the new version").clicked();
                }
                UpdateState::Failed(e) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                    check = ui.small_button("Try again").clicked();
                }
            }
        });
        *changed |= ui.checkbox(&mut self.s.update_check, "Look for a new version when the app starts").changed();
        if check {
            self.check_update(true);
        }
        if install {
            self.install_update();
        }
        if restart {
            self.restart_after_update();
        }
    }
}

/// A row of widgets in the middle of the available width (its width is known from the frame
/// before).
impl App {
    /// Ollama's own row: its state, Start / Stop / Log, and whether the app starts it. Returns
    /// whether a setting changed.
    fn ollama_row(&mut self, ui: &mut Ui) -> bool {
        use agora_core::ollama_server::State as S;
        let mut changed = false;
        let host = self.host.clone();
        let ollama = host.ollama();
        let status = ollama.status();
        let asking = self.s.ollama_models.is_none();
        ui.horizontal(|ui| {
            ui.label("Ollama");
            let state = match status.state {
                S::Running if status.ours => "running, started by this app".to_string(),
                S::Running => "running, started elsewhere".to_string(),
                S::Starting => "starting…".to_string(),
                s => s.as_str().to_string(),
            };
            ui.weak(state);
            if status.state == S::Starting || asking {
                ui.spinner();
            }
            match status.state {
                S::Running | S::Starting => {
                    if status.ours && ui.small_button("Stop").on_hover_text("Stops the Ollama this app started").clicked() {
                        let host = self.host.clone();
                        // a polite stop may take a few seconds
                        std::thread::spawn(move || host.ollama().stop());
                    }
                }
                S::NotInstalled => {}
                S::Stopped | S::Failed => {
                    if ui.add_enabled(!asking, egui::Button::new("Start").small()).on_hover_text("Runs ollama serve").clicked() {
                        self.load_ollama_models_with(true);
                    }
                }
            }
        });
        changed |= ui
            .checkbox(&mut self.s.ollama_autostart, "Start Ollama when it isn't running")
            .on_hover_text("Runs ollama serve when shared models need it and stops it when the app closes. An Ollama you started yourself is never stopped.")
            .changed();
        if status.state == S::Failed
            && let Some(m) = &status.message
        {
            ui.colored_label(ui.visuals().error_fg_color, m.lines().next().unwrap_or_default());
        }
        egui::CollapsingHeader::new(RichText::new("Log").small()).id_salt("ollama-log").show(ui, |ui| {
            ui.weak(ollama.log_path().display().to_string());
            egui::ScrollArea::vertical().id_salt("ollama-log-text").max_height(160.0).stick_to_bottom(true).show(ui, |ui| {
                ui.label(RichText::new(ollama.log()).monospace().small());
            });
        });
        // the state changes on its own (starting, ended)
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        changed
    }

    /// The model servers of `config.toml`: their state, Start / Stop / Pin / Log, and which
    /// are shared. Returns whether a setting changed.
    fn local_servers_ui(&mut self, ui: &mut Ui) -> bool {
        use agora_core::local_servers::State as S;
        let mut changed = false;
        // Some(None): add one; Some(Some(i)): change the i-th
        let mut edit: Option<Option<usize>> = None;
        let host = self.host.clone();
        let servers = host.servers();
        let list = servers.list();
        let (used, _) = servers.budget();
        let budget = self.s.gpu_budget_gb;
        ui.add_space(6.0);
        ui.label("Local model servers");
        ui.label(
            RichText::new(
                "Started when someone asks for their model, stopped when idle. Shared ones are offered to everyone on your Agora server; \
                 what people send them is processed on this computer.",
            )
            .small()
            .weak(),
        );
        ui.horizontal(|ui| {
            ui.label(if budget > 0.0 { format!("GPU memory: {used:.0} of {budget:.0} GB") } else { format!("GPU memory: {used:.0} GB (no limit)") });
            ui.label("Budget");
            changed |= ui.add(egui::DragValue::new(&mut self.s.gpu_budget_gb).range(0.0..=1024.0).suffix(" GB")).on_hover_text("0: no limit").changed();
        });
        // as saved; the manager leaves out entries that fail their check
        let infos: Vec<agora_core::local_servers::ServerInfo> = self
            .s
            .local_servers
            .iter()
            .map(|c| {
                list.iter().find(|l| l.id == c.id).cloned().unwrap_or_else(|| agora_core::local_servers::ServerInfo {
                    id: c.id.clone(),
                    model: c.model.clone(),
                    kind: c.kind,
                    state: S::Stopped,
                    gpu_gb: c.gpu_gb,
                    shared: c.shared,
                    pinned: c.pinned,
                    external: false,
                    in_flight: 0,
                    requests_last_hour: 0,
                    context_length: c.context_length,
                    error: c.check().err(),
                })
            })
            .collect();
        for (i, info) in infos.iter().enumerate() {
            ui.horizontal(|ui| {
                let share_allowed = self.s.policy.shares(info.kind);
                let mut shared = self.s.local_servers[i].shared;
                let label = format!("{} ({})", info.model, info.kind.as_str());
                if ui
                    .add_enabled(share_allowed || shared, egui::Checkbox::new(&mut shared, label))
                    .on_hover_text(if share_allowed {
                        "Shared with the people of your Agora server"
                    } else {
                        "Your organization doesn't take this kind of model"
                    })
                    .changed()
                {
                    self.s.local_servers[i].shared = shared;
                    changed = true;
                }
                let state = match info.state {
                    S::Ready if info.external => "ready (started elsewhere)".to_string(),
                    S::Working => format!("working ({})", info.in_flight),
                    s => s.as_str().to_string(),
                };
                ui.weak(format!("{state}, {} GB, {} in the last hour", info.gpu_gb, info.requests_last_hour));
                match info.state {
                    S::Stopped | S::Failed => {
                        if ui.small_button("Start").clicked()
                            && let Err(e) = servers.start(&info.id)
                        {
                            self.s.local_server_error = Some(e);
                        }
                    }
                    _ => {
                        if ui.small_button("Stop").clicked() {
                            let id = info.id.clone();
                            let host = self.host.clone();
                            // a polite stop may take a few seconds
                            std::thread::spawn(move || host.servers().stop(&id));
                        }
                    }
                }
                let mut pinned = info.pinned;
                if ui.toggle_value(&mut pinned, "Pin").on_hover_text("Never stop it for being idle").changed() {
                    servers.pin(&info.id, pinned);
                    self.s.local_servers[i].pinned = pinned;
                    changed = true;
                }
                if ui.small_button("Edit").on_hover_text("Change its program, port, memory and more").clicked() {
                    edit = Some(Some(i));
                }
            });
            if let Some(e) = &info.error {
                ui.colored_label(ui.visuals().error_fg_color, e.lines().next().unwrap_or_default());
            }
            egui::CollapsingHeader::new(RichText::new("Log").small()).id_salt(("local-server-log", &info.id)).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt(("log", &info.id)).max_height(160.0).stick_to_bottom(true).show(ui, |ui| {
                    ui.label(RichText::new(servers.log(&info.id)).monospace().small());
                });
            });
        }
        if let Some(e) = &self.s.local_server_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if ui.button("Add a server…").on_hover_text("llama-server, or a Python server of a speech, image or video model").clicked() {
            edit = Some(None);
        }
        if let Some(index) = edit {
            self.open_server_form(index);
        }
        // states change on their own (starting, idle stop)
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        changed
    }
}

fn centered_row(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    let id = ui.id().with(id);
    let known: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let pad = ((ui.available_width() - known) / 2.0).max(0.0);
    let row = ui.horizontal(|ui| {
        ui.add_space(pad);
        let start = ui.cursor().left();
        add(ui);
        ui.min_rect().right() - start
    });
    if (row.inner - known).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, row.inner));
        ui.ctx().request_repaint();
    }
}

/// A titled card of the side panel.
pub fn section(ui: &mut Ui, icon: Icon, title: &str, add: impl FnOnce(&mut Ui)) {
    theme::card(ui.visuals()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add(icon.image(ui));
            ui.label(RichText::new(title).strong());
        });
        ui.add_space(2.0);
        add(ui);
    });
}
