//! The SSH bridge in the window: opening and closing it (a card of the side panel), and the
//! log of what goes through it, where single commands and chats are ended.

use std::time::Duration;

use agora_core::ssh_bridge::{Entry, Status};
use egui::{Align, Color32, Layout, RichText, Ui};

use crate::app::App;
use crate::chat::output_block;
use crate::icons::{Icon, icon_button};
use crate::markdown;
use crate::panels::section;
use crate::theme;

/// What was clicked in the log; done after it is drawn (drawing holds the log).
enum Act {
    End(String),
    EndChat(String),
    AllowChat(String),
}

impl App {
    /// The card in the side panel.
    pub fn bridge_ui(&mut self, ui: &mut Ui) {
        section(ui, Icon::Terminal, "SSH bridge", |ui| {
            let open = self.host.ssh().is_open();
            let rules = self.s.policy.bridge.clone().unwrap_or_default();
            if open {
                ui.label(RichText::new("● Open: chats can run commands on hosts through this computer").small().color(theme::WARN));
            } else {
                let about = "Closed. Open it to let the model run commands on hosts this computer reaches (VPN, Tailscale, your SSH keys), also from a cloud environment.";
                ui.label(RichText::new(about).small().weak());
            }
            let hosts: Vec<&str> = rules.hosts.iter().map(|h| h.trim()).filter(|h| !h.is_empty()).collect();
            let hosts = if hosts.is_empty() { "any host".to_string() } else { format!("only {}", hosts.join(", ")) };
            let asks = if rules.approval == "auto" { "commands run without asking" } else { "you confirm commands" };
            ui.label(RichText::new(format!("{hosts} · {asks}")).small().weak());
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(if open { "Close the bridge" } else { "Open the bridge" }).clicked() {
                    self.set_ssh_bridge(!open);
                }
                if ui.small_button("Bridge log").clicked() {
                    self.s.bridge_log_open = true;
                }
            });
            self.host.ssh().read(|entries, _| {
                for e in entries.iter().take(4) {
                    let (text, color) = status(e, ui);
                    ui.add(egui::Label::new(RichText::new(line(e)).small().monospace().color(color)).truncate()).on_hover_text(format!("{} ({text})", line(e)));
                }
            });
        });
    }

    /// The window with everything that went through the bridge.
    pub fn bridge_window(&mut self, ctx: &egui::Context) {
        if !self.s.bridge_log_open {
            return;
        }
        let mut shown = true;
        let mut acts = Vec::new();
        let mut switch = None;
        let mut clear = false;
        let open = self.host.ssh().is_open();
        let active = self.host.ssh().active();
        egui::Window::new("SSH bridge").open(&mut shown).default_size([760.0, 540.0]).collapsible(false).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (color, text) = match (open, active) {
                    (false, _) => (ui.visuals().weak_text_color(), "Closed: nothing runs through this computer".to_string()),
                    (true, 0) => (theme::WARN, "Open, nothing running".to_string()),
                    (true, n) => (theme::WARN, format!("Open, {n} running")),
                };
                ui.label(RichText::new(format!("● {text}")).color(color));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if open {
                        if ui.button("Close the bridge").on_hover_text("Ends every command and lets nothing more through").clicked() {
                            switch = Some(false);
                        }
                    } else if ui.add_enabled(self.s.policy.bridge.is_some(), egui::Button::new("Open the bridge")).clicked() {
                        switch = Some(true);
                    }
                    if icon_button(ui, Icon::Trash, "Empty the log (what runs stays; your organization keeps its own record)").clicked() {
                        clear = true;
                    }
                });
            });
            ui.separator();
            let title = |chat: &str| self.s.chats.iter().find(|c| c.id == chat).map(|c| c.title.clone()).unwrap_or_else(|| "Another chat".into());
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                self.host.ssh().read(|entries, ended| {
                    if entries.is_empty() {
                        ui.weak("Nothing went through the bridge yet. Every command, its input and what the host answers show here.");
                    }
                    // by chat, the one used last first
                    let mut chats: Vec<&str> = Vec::new();
                    for e in entries {
                        if !chats.contains(&e.chat.as_str()) {
                            chats.push(&e.chat);
                        }
                    }
                    for chat in chats {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(Icon::Chat.image(ui));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ended.contains(chat) {
                                    if ui.small_button("Allow it again").clicked() {
                                        acts.push(Act::AllowChat(chat.to_string()));
                                    }
                                    ui.label(RichText::new("ended").small().color(theme::WARN));
                                } else if open
                                    && ui
                                        .small_button("End for this chat")
                                        .on_hover_text("Ends its commands and refuses further ones; other chats go on")
                                        .clicked()
                                {
                                    acts.push(Act::EndChat(chat.to_string()));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(title(chat)).strong()).truncate());
                                });
                            });
                        });
                        for e in entries.iter().filter(|e| e.chat == chat) {
                            entry_ui(ui, e, &mut acts);
                        }
                    }
                });
            });
        });
        for act in acts {
            match act {
                Act::End(id) => self.host.ssh().end(&id),
                Act::EndChat(chat) => self.host.end_ssh_chat(&chat),
                Act::AllowChat(chat) => self.host.ssh().allow_chat(&chat),
            }
        }
        if clear {
            self.host.ssh().clear_log();
        }
        if let Some(on) = switch {
            self.set_ssh_bridge(on);
        }
        if active > 0 {
            // the seconds of what runs
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        self.s.bridge_log_open = shown;
    }
}

/// `host $ command`, on one line.
fn line(e: &Entry) -> String {
    let command = e.command.lines().next().unwrap_or_default();
    let more = if e.command.lines().count() > 1 { " …" } else { "" };
    if e.host.is_empty() { format!("{command}{more}") } else { format!("{} $ {command}{more}", e.host) }
}

fn status(e: &Entry, ui: &Ui) -> (String, Color32) {
    let text = ui.visuals().text_color();
    match e.status {
        Status::Asking => ("waits for you".into(), theme::WARN),
        Status::Running => ("running".into(), text),
        Status::Exited(0) => ("ok".into(), text),
        Status::Exited(c) => (format!("exit code {c}"), theme::DANGER),
        Status::Failed => ("failed".into(), theme::DANGER),
        Status::TimedOut => ("timed out".into(), theme::DANGER),
        Status::Declined => ("declined".into(), theme::WARN),
        Status::Ended => ("ended".into(), theme::WARN),
    }
}

fn entry_ui(ui: &mut Ui, e: &Entry, acts: &mut Vec<Act>) {
    let id = egui::Id::new(("ssh-entry", &e.id));
    let running = e.status.active();
    theme::card(ui.visuals()).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let opened = state.is_open();
        ui.horizontal(|ui| {
            ui.label(RichText::new(chrono::DateTime::<chrono::Local>::from(e.started).format("%H:%M:%S").to_string()).small().weak());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if running && ui.small_button("End").on_hover_text("Closes the connection; the command may go on on the host").clicked() {
                    acts.push(Act::End(e.id.clone()));
                }
                let (text, color) = status(e, ui);
                let took = e.took.or_else(|| (e.status == Status::Running).then(|| e.started.elapsed().unwrap_or_default()));
                let took = took.map(|t| if t.as_secs() < 10 { format!(", {:.1} s", t.as_secs_f32()) } else { format!(", {} s", t.as_secs()) });
                ui.label(RichText::new(format!("{text}{}", took.unwrap_or_default())).small().color(color));
                if e.status == Status::Running {
                    ui.spinner();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let label = egui::Label::new(RichText::new(line(e)).monospace()).truncate().sense(egui::Sense::click());
                    if ui.add(label).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        state.set_open(!opened);
                    }
                });
            });
        });
        state.store(ui.ctx());
        if opened {
            markdown::code_block(ui, id.with("command"), if e.host.is_empty() { "this computer" } else { &e.host }, &e.command);
            if !e.stdin.is_empty() {
                markdown::code_block(ui, id.with("stdin"), "input", &e.stdin);
            }
        }
        // the output while it runs, and afterwards when opened
        if (opened || running) && !e.output.is_empty() {
            output_block(ui, id.with("output"), &e.output, running);
        } else if opened && !running {
            ui.label(RichText::new("No output.").small().weak());
        }
    });
}
