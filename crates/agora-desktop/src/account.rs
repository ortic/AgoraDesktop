//! The account window: what the web app's settings and pages offer besides chatting. The
//! month's usage, the projects (instructions, files), the cloud environments (start, stop,
//! keep running), the devices signed in, API tokens, and the services whose tools and
//! knowledge models use in the person's name.

use std::collections::HashMap;
use std::path::PathBuf;

use egui::{Align, Layout, RichText, Ui};
use serde_json::{Value, json};

use crate::app::{App, Event};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Page {
    Usage,
    Projects,
    /// one project, opened from the list
    Project,
    Cloud,
    Devices,
    Tokens,
    Services,
}

impl Page {
    const SHOWN: [(Page, &'static str); 6] = [
        (Page::Usage, "Usage"),
        (Page::Projects, "Projects"),
        (Page::Cloud, "Cloud environments"),
        (Page::Services, "Services"),
        (Page::Devices, "Devices"),
        (Page::Tokens, "API tokens"),
    ];
}

/// What the window holds.
#[derive(Default)]
pub struct Account {
    pub page: Option<Page>,
    pub data: HashMap<Page, Value>,
    pub busy: bool,
    pub error: Option<String>,
    /// a token just made: shown once
    pub made: Option<String>,
    pub token_name: String,
    pub env_name: String,
    /// the project opened, and its fields being edited: name, description, instructions
    pub project: Option<String>,
    pub edit: Option<(String, String, String)>,
    /// a service being connected with a token: path of its token, name, token
    pub connecting: Option<(String, String, String)>,
}

impl Account {
    pub fn loaded(&mut self, page: Page, result: Result<Value, String>) {
        match result {
            Ok(v) => {
                if page == Page::Project {
                    self.edit = Some((str(&v, "name"), str(&v, "description"), str(&v, "instructions")));
                }
                self.data.insert(page, v);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn page(&self) -> Page {
        self.page.unwrap_or(Page::Usage)
    }
}

fn str(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

fn list(v: Option<&Value>) -> Vec<Value> {
    v.and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

/// A day or a moment, as people read it.
fn date(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
        Err(_) if iso.is_empty() => "never".into(),
        Err(_) => iso.to_string(),
    }
}

fn money(v: &Value) -> String {
    format!("${:.2}", v.as_f64().unwrap_or(0.0))
}

impl App {
    pub fn open_account(&mut self, page: Page) {
        let mut a = self.s.account.take().unwrap_or_default();
        a.page = Some(page);
        a.error = None;
        self.s.account = Some(a);
        self.load_account(page);
    }

    /// Loads what a page shows.
    pub fn load_account(&mut self, page: Page) {
        let Some(client) = self.client_ref().cloned() else { return };
        let project = self.s.account.as_ref().and_then(|a| a.project.clone());
        let tx = self.sender();
        std::thread::spawn(move || {
            let get = |path: &str| client.get::<Value>(path).map_err(|e| e.to_string());
            let result = match page {
                Page::Usage => get("/me/usage"),
                Page::Projects => get("/projects"),
                Page::Project => match project {
                    Some(id) => get(&format!("/projects/{id}")),
                    None => Ok(Value::Null),
                },
                Page::Cloud => get("/cloud"),
                Page::Devices => get("/me/devices"),
                Page::Tokens => get("/me/tokens"),
                Page::Services => get("/mcp-servers").and_then(|mcp| Ok(json!({ "mcp": mcp, "connectors": get("/connectors")? }))),
            };
            tx(Event::Account(page, result));
        });
    }

    /// A change: `method` on `path`; the page loads again afterwards.
    fn account_act(&mut self, page: Page, method: &'static str, path: String, body: Value) {
        let Some(client) = self.client_ref().cloned() else { return };
        if let Some(a) = self.s.account.as_mut() {
            a.busy = true;
            a.error = None;
        }
        let tx = self.sender();
        std::thread::spawn(move || {
            let result = match method {
                "DELETE" => client.delete(&path).map(|_| Value::Null),
                "PATCH" => client.patch::<Value>(&path, &body),
                "PUT" => client.put::<Value>(&path, &body),
                _ => client.post::<Value>(&path, &body),
            };
            tx(Event::AccountDone(page, result.map_err(|e| e.to_string())));
        });
    }

    /// Asks the server for a sign-in page (OAuth) and opens it in the browser.
    fn oauth(&mut self, id: &str) {
        let Some(client) = self.client_ref().cloned() else { return };
        let (tx, ctx, id) = (self.sender(), self.ctx_ref().clone(), id.to_string());
        std::thread::spawn(move || {
            let result = client.post::<Value>(&format!("/mcp-servers/{id}/oauth"), &json!({}));
            if let Ok(v) = &result
                && let Some(url) = v["url"].as_str().filter(|u| u.starts_with("http"))
            {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            tx(Event::AccountDone(Page::Services, result.map(|_| Value::Null).map_err(|e| e.to_string())));
        });
    }

    fn add_project_files(&mut self, project: String) {
        let Some(client) = self.client_ref().cloned() else { return };
        let tx = self.sender();
        std::thread::spawn(move || {
            let files: Vec<PathBuf> = rfd::FileDialog::new().set_title("Files for the project").pick_files().unwrap_or_default();
            if files.is_empty() {
                return;
            }
            let failed: Vec<String> = files.iter().filter_map(|f| client.add_project_file(&project, f).err()).collect();
            let result = if failed.is_empty() { Ok(Value::Null) } else { Err(failed.join(" ")) };
            tx(Event::AccountDone(Page::Project, result));
        });
    }

    pub fn account_window(&mut self, ctx: &egui::Context) {
        if self.s.account.is_none() {
            return;
        }
        let mut open = true;
        let mut chosen = None;
        egui::Window::new("Account").open(&mut open).default_size([720.0, 520.0]).collapsible(false).show(ctx, |ui| {
            let page = self.s.account.as_ref().map(|a| a.page()).unwrap_or(Page::Usage);
            ui.horizontal_wrapped(|ui| {
                for (p, label) in Page::SHOWN {
                    let on = page == p || (p == Page::Projects && page == Page::Project);
                    if ui.selectable_label(on, label).clicked() {
                        chosen = Some(p);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Open the web app").clicked() {
                        self.open_in_browser("/");
                    }
                });
            });
            ui.separator();
            let a = self.s.account.as_ref().expect("checked");
            if let Some(e) = a.error.clone() {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            if a.busy {
                ui.spinner();
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match page {
                Page::Usage => self.usage_page(ui),
                Page::Projects => self.projects_page(ui),
                Page::Project => self.project_page(ui),
                Page::Cloud => self.cloud_page(ui),
                Page::Devices => self.devices_page(ui),
                Page::Tokens => self.tokens_page(ui),
                Page::Services => self.services_page(ui),
            });
        });
        if let Some(p) = chosen {
            self.open_account(p);
        }
        if !open {
            self.s.account = None;
        }
    }

    fn data(&self, page: Page) -> Option<&Value> {
        self.s.account.as_ref().and_then(|a| a.data.get(&page))
    }

    fn usage_page(&mut self, ui: &mut Ui) {
        let Some(u) = self.data(Page::Usage).cloned() else {
            ui.weak("Loading…");
            return;
        };
        let b = &u["budget"];
        let spent = b["spent"].as_f64().unwrap_or(0.0);
        match b["limit"].as_f64() {
            Some(limit) if limit > 0.0 => {
                ui.label(RichText::new(format!("{} of {} this month", money(&b["spent"]), money(&b["limit"]))).strong());
                ui.add(egui::ProgressBar::new((spent / limit).clamp(0.0, 1.0) as f32).show_percentage());
                ui.weak(format!("Budget set by {}", str(b, "source")));
            }
            _ => {
                ui.label(RichText::new(format!("{} this month", money(&b["spent"]))).strong());
                ui.weak("No budget limits your use.");
            }
        }
        ui.add_space(8.0);
        ui.label(RichText::new("By model").strong());
        let models = list(Some(&u["models"]));
        if models.is_empty() {
            ui.weak("Nothing used yet this month.");
        }
        egui::Grid::new("usage-models").striped(true).num_columns(5).show(ui, |ui| {
            for h in ["Model", "Requests", "Tokens in", "Tokens out", "Cost"] {
                ui.label(RichText::new(h).small().weak());
            }
            ui.end_row();
            for m in &models {
                ui.label(str(m, "model"));
                for k in ["requests", "inputTokens", "outputTokens"] {
                    ui.label(crate::chat::thousands(m[k].as_i64().unwrap_or(0)));
                }
                ui.label(money(&m["costUsd"]));
                ui.end_row();
            }
        });
        let days = list(Some(&u["days"]));
        if !days.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("By day").strong());
            let most = days.iter().filter_map(|d| d["costUsd"].as_f64()).fold(0.0f64, f64::max).max(0.0001);
            for d in &days {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(str(d, "day")).monospace().small());
                    let cost = d["costUsd"].as_f64().unwrap_or(0.0);
                    ui.add(
                        egui::ProgressBar::new((cost / most) as f32)
                            .desired_width(240.0)
                            .text(format!("${cost:.2} · {} requests", d["requests"].as_i64().unwrap_or(0))),
                    );
                });
            }
        }
    }

    fn projects_page(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.weak("Chats that belong together: the model gets a project's instructions and files with every message in it.");
            if ui.button("New project…").clicked() {
                self.s.new_project = Some(Default::default());
            }
        });
        let projects = list(self.data(Page::Projects));
        let mut open = None;
        for p in &projects {
            theme::card(ui.visuals()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(str(p, "name")).strong());
                    if !p["mine"].as_bool().unwrap_or(false) {
                        ui.weak(format!("shared by {}", str(p, "owner")));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Open").clicked() {
                            open = Some(str(p, "id"));
                        }
                    });
                });
                if !str(p, "description").is_empty() {
                    ui.weak(str(p, "description"));
                }
            });
        }
        if projects.is_empty() {
            ui.weak("No projects yet.");
        }
        if let Some(id) = open {
            if let Some(a) = self.s.account.as_mut() {
                a.project = Some(id);
                a.data.remove(&Page::Project);
                a.edit = None;
            }
            self.open_account(Page::Project);
        }
    }

    fn project_page(&mut self, ui: &mut Ui) {
        let Some(p) = self.data(Page::Project).cloned().filter(|p| p.is_object()) else {
            ui.weak("Loading…");
            return;
        };
        let id = str(&p, "id");
        let mine = p["mine"].as_bool().unwrap_or(false);
        let (mut save, mut delete, mut files, mut remove, mut chats, mut back) = (false, false, false, None, false, false);
        if ui.link("‹ All projects").clicked() {
            back = true;
        }
        let a = self.s.account.as_mut().expect("open");
        if let Some((name, description, instructions)) = a.edit.as_mut() {
            ui.label("Name");
            ui.add_enabled(mine, egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
            ui.label("What it is for");
            ui.add_enabled(mine, egui::TextEdit::singleline(description).desired_width(f32::INFINITY));
            ui.label("Instructions");
            ui.add_enabled(mine, egui::TextEdit::multiline(instructions).desired_rows(6).desired_width(f32::INFINITY));
        }
        ui.horizontal(|ui| {
            if mine && ui.button("Save").clicked() {
                save = true;
            }
            if ui.button("Its chats").on_hover_text("Shows the project's chats in the list").clicked() {
                chats = true;
            }
            if let Some(url) = p["gitUrl"].as_str().filter(|u| u.starts_with("http")) {
                ui.hyperlink_to("Repository", url);
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Files").strong());
            if mine && ui.small_button("Add…").clicked() {
                files = true;
            }
        });
        for f in list(Some(&p["files"])) {
            ui.horizontal(|ui| {
                ui.label(str(&f, "name"));
                ui.weak(format!("{} kB", f["size"].as_u64().unwrap_or(0).div_ceil(1000)));
                if mine && ui.small_button("×").on_hover_text("Remove the file from the project").clicked() {
                    remove = Some(str(&f, "id"));
                }
            });
        }
        ui.add_space(8.0);
        ui.weak(format!(
            "Shared: {}. Sharing, the cloud environment and what runs without asking are set in the web app.",
            match p["access"].as_str().unwrap_or("private") {
                "private" => "no",
                "organization" => "with everyone",
                other => other,
            }
        ));
        if mine {
            ui.add_space(8.0);
            if ui.button(RichText::new("Delete the project").color(theme::DANGER)).clicked() {
                delete = true;
            }
        }
        if save && let Some((name, description, instructions)) = a.edit.clone() {
            self.account_act(
                Page::Project,
                "PATCH",
                format!("/projects/{id}"),
                json!({ "name": name, "description": description, "instructions": instructions }),
            );
        }
        if files {
            self.add_project_files(id.clone());
        }
        if let Some(f) = remove {
            self.account_act(Page::Project, "DELETE", format!("/projects/{id}/files/{f}"), Value::Null);
        }
        if delete {
            self.account_act(Page::Projects, "DELETE", format!("/projects/{id}"), Value::Null);
            back = true;
        }
        if chats {
            self.choose_project(&id);
            self.s.account = None;
            return;
        }
        if back {
            self.open_account(Page::Projects);
        }
    }

    fn cloud_page(&mut self, ui: &mut Ui) {
        let Some(info) = self.data(Page::Cloud).cloned() else {
            ui.weak("Loading…");
            return;
        };
        if !info["available"].as_bool().unwrap_or(false) {
            ui.weak("Cloud environments aren't available to you.");
            return;
        }
        ui.weak("Virtual machines on the server: models work on code in them while this computer is off.");
        let default = str(&info, "defaultEnvId");
        let mut act: Option<(&'static str, String, Value)> = None;
        for e in list(Some(&info["envs"])) {
            let id = str(&e, "id");
            let base = format!("/cloud/envs/{id}");
            theme::card(ui.visuals()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(str(&e, "name")).strong());
                    if id == default {
                        ui.weak("default");
                    }
                    if !e["mine"].as_bool().unwrap_or(false) {
                        ui.weak(format!("of {}", str(&e, "owner")));
                    }
                    let status = str(&e, "status");
                    let color = match status.as_str() {
                        "running" => theme::SUCCESS,
                        "starting" | "stopping" => theme::WARN,
                        _ => ui.visuals().weak_text_color(),
                    };
                    ui.label(RichText::new(&status).small().color(color));
                });
                ui.weak(format!(
                    "{} CPUs · {} MiB · {:.0} GiB disk · {}",
                    e["cpus"].as_f64().unwrap_or(0.0),
                    e["memoryMib"].as_i64().unwrap_or(0),
                    e["diskGib"].as_f64().unwrap_or(0.0),
                    str(&e, "image")
                ));
                if let Some(err) = e["lastError"].as_str().filter(|s| !s.is_empty()) {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                for f in list(Some(&e["folders"])) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(str(&f, "path")).monospace().small());
                        if let Some(addr) = f["address"].as_str().filter(|a| a.starts_with("http")) {
                            ui.hyperlink_to("web app", addr);
                        }
                    });
                }
                for p in list(Some(&e["ports"])) {
                    ui.weak(format!("{} — port {} at {}", str(&p, "name"), p["guestPort"], str(&p, "address")));
                }
                if e["manage"].as_bool().unwrap_or(false) {
                    ui.horizontal(|ui| {
                        match str(&e, "status").as_str() {
                            "running" => {
                                if ui.button("Stop").clicked() {
                                    act = Some(("POST", format!("{base}/stop"), json!({})));
                                }
                                if ui.button("Restart").clicked() {
                                    act = Some(("POST", format!("{base}/restart"), json!({})));
                                }
                            }
                            "starting" => {
                                if ui.button("Stop").clicked() {
                                    act = Some(("POST", format!("{base}/stop"), json!({})));
                                }
                            }
                            _ => {
                                if ui.button("Start").clicked() {
                                    act = Some(("POST", format!("{base}/start"), json!({})));
                                }
                            }
                        }
                        let mut keep = e["keepRunning"].as_bool().unwrap_or(false);
                        if info["config"]["allowKeepRunning"].as_bool().unwrap_or(false) && ui.checkbox(&mut keep, "Keep running").changed() {
                            act = Some(("PATCH", base.clone(), json!({ "keepRunning": keep })));
                        }
                        if id != default && ui.small_button("Make default").clicked() {
                            act = Some(("PATCH", base.clone(), json!({ "default": true })));
                        }
                        if e["noticeAt"].is_string() && ui.small_button("Still needed").clicked() {
                            act = Some(("PATCH", base.clone(), json!({ "keep": true })));
                        }
                    });
                }
            });
        }
        let max = info["maxEnvs"].as_u64().unwrap_or(0) as usize;
        let mine = list(Some(&info["envs"])).iter().filter(|e| e["mine"].as_bool().unwrap_or(false)).count();
        if mine < max {
            ui.horizontal(|ui| {
                let a = self.s.account.as_mut().expect("open");
                ui.add(egui::TextEdit::singleline(&mut a.env_name).hint_text("Name of a new environment").desired_width(220.0));
                if ui.add_enabled(!a.env_name.trim().is_empty(), egui::Button::new("Create")).clicked() {
                    act = Some(("POST", "/cloud/envs".into(), json!({ "name": a.env_name.trim() })));
                    a.env_name.clear();
                }
            });
        }
        ui.weak("Files, the terminal, ports and sharing are in the web app.");
        if let Some((method, path, body)) = act {
            self.account_act(Page::Cloud, method, path, body);
        }
    }

    fn devices_page(&mut self, ui: &mut Ui) {
        ui.weak("Agora Desktop and Agora for Android, signed in with your account. Signing one out stops its access at once.");
        let mine = self.cfg_device_id();
        let mut revoke = None;
        for d in list(self.data(Page::Devices)).into_iter().filter(|d| d["revokedAt"].is_null()) {
            ui.horizontal(|ui| {
                let id = str(&d, "id");
                let dot = if d["connected"].as_bool().unwrap_or(false) { theme::SUCCESS } else { ui.visuals().weak_text_color() };
                ui.label(RichText::new("●").color(dot));
                ui.label(RichText::new(str(&d, "name")).strong());
                ui.weak(format!("{} {} · seen {}", str(&d, "platform"), str(&d, "appVersion"), date(d["lastSeenAt"].as_str().unwrap_or_default())));
                if id == mine {
                    ui.weak("(this computer)");
                } else if ui.small_button("Sign out").clicked() {
                    revoke = Some(id);
                }
            });
        }
        if let Some(id) = revoke {
            self.account_act(Page::Devices, "DELETE", format!("/me/devices/{id}"), Value::Null);
        }
    }

    fn tokens_page(&mut self, ui: &mut Ui) {
        ui.weak("Personal tokens (agt_…) for your own tools and scripts: they act as you, with your models and budget.");
        let mut act = None;
        {
            let a = self.s.account.as_mut().expect("open");
            if let Some(t) = a.made.clone() {
                theme::card(ui.visuals()).show(ui, |ui| {
                    ui.label("Copy it now: it isn't shown again.");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&t).monospace());
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(t.clone());
                        }
                        if ui.small_button("Done").clicked() {
                            a.made = None;
                        }
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut a.token_name).hint_text("Name of a new token").desired_width(220.0));
                if ui.add_enabled(!a.token_name.trim().is_empty(), egui::Button::new("Create")).clicked() {
                    act = Some(("POST", "/me/tokens".to_string(), json!({ "name": a.token_name.trim() })));
                    a.token_name.clear();
                }
            });
        }
        for t in list(self.data(Page::Tokens)) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(str(&t, "name")).strong());
                ui.weak(format!("made {} · used {}", date(&str(&t, "createdAt")), date(&str(&t, "lastUsedAt"))));
                if let Some(x) = t["expiresAt"].as_str() {
                    ui.weak(format!("· expires {}", date(x)));
                }
                if ui.small_button("Revoke").clicked() {
                    act = Some(("DELETE", format!("/me/tokens/{}", str(&t, "id")), Value::Null));
                }
            });
        }
        if let Some((m, path, body)) = act {
            self.account_act(Page::Tokens, m, path, body);
        }
    }

    fn services_page(&mut self, ui: &mut Ui) {
        let Some(d) = self.data(Page::Services).cloned() else {
            ui.weak("Loading…");
            return;
        };
        let mut act: Option<(&'static str, String, Value)> = None;
        let mut oauth = None;
        let mut connect = None;
        ui.label(RichText::new("Tools of your services").strong());
        ui.weak("Services whose tools models use in your name (the Tools switch). Signing in with OAuth opens the browser.");
        for s in list(Some(&d["mcp"])) {
            let id = str(&s, "id");
            ui.horizontal(|ui| {
                ui.label(RichText::new(str(&s, "name")).strong());
                let connected = s["connected"].as_bool().unwrap_or(false);
                let auth = str(&s, "auth");
                if auth == "server" {
                    ui.weak("set up for everyone");
                    return;
                }
                ui.weak(if connected { "connected" } else { "not connected" });
                if connected && ui.small_button("Disconnect").clicked() {
                    act = Some(("DELETE", format!("/mcp-servers/{id}/connection"), Value::Null));
                }
                if auth == "oauth" {
                    if ui.small_button(if connected { "Sign in again" } else { "Sign in ↗" }).clicked() {
                        oauth = Some(id.clone());
                    }
                } else if !connected && ui.small_button("Connect…").clicked() {
                    connect = Some((format!("/mcp-servers/{id}/token"), str(&s, "name")));
                }
            });
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Knowledge sources").strong());
        ui.weak("Searched with your own permissions (the Knowledge switch): connect with a personal token of the service.");
        for c in list(Some(&d["connectors"])) {
            let id = str(&c, "id");
            ui.horizontal(|ui| {
                ui.label(RichText::new(str(&c, "name")).strong());
                let connected = c["connected"].as_bool().unwrap_or(false);
                ui.weak(if connected { "connected" } else { "not connected" });
                if connected {
                    if ui.small_button("Disconnect").clicked() {
                        act = Some(("DELETE", format!("/connectors/{id}/token"), Value::Null));
                    }
                } else if ui.small_button("Connect…").clicked() {
                    connect = Some((format!("/connectors/{id}/token"), str(&c, "name")));
                }
            });
        }
        let a = self.s.account.as_mut().expect("open");
        if let Some((path, name)) = connect {
            a.connecting = Some((path, name, String::new()));
        }
        let mut close = false;
        if let Some((path, name, token)) = a.connecting.as_mut() {
            ui.add_space(8.0);
            theme::card(ui.visuals()).show(ui, |ui| {
                ui.label(format!("Connect {name} with a personal token"));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(token).password(true).desired_width(300.0));
                    if ui.add_enabled(!token.trim().is_empty(), egui::Button::new("Connect")).clicked() {
                        act = Some(("PUT", path.clone(), json!({ "token": token.trim() })));
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        }
        if close {
            a.connecting = None;
        }
        if let Some(id) = oauth {
            self.oauth(&id);
        }
        if let Some((m, path, body)) = act {
            self.account_act(Page::Services, m, path, body);
        }
    }
}
