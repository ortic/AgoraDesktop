//! The dialog that adds, changes and removes a local model server (a `[[local_servers]]` entry
//! of `config.toml`).

use std::path::{Path, PathBuf};

use agora_core::local_servers::{Kind, ServerConfig};
use egui::RichText;

use crate::app::{App, Event};

/// What the dialog holds while it is open.
#[derive(Clone, Default, PartialEq)]
pub struct ServerForm {
    /// the entry it changes (its place in the list); `None`: a new one
    pub editing: Option<usize>,
    /// the entry as typed; `args`, `env` and `context_length` are edited as text below
    pub cfg: ServerConfig,
    /// the arguments on one line, quoted where they hold spaces
    pub args: String,
    /// `NAME=value`, one per line
    pub env: String,
    pub context_length: String,
    /// the id follows the model name until it is typed itself
    pub id_follows_model: bool,
    /// Remove was pressed once
    pub confirm_remove: bool,
}

/// A path the dialog asked to be chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathField {
    Folder,
    Command,
    ApiKeyFile,
}

/// How a new entry starts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Preset {
    LlamaServer,
    Python,
}

impl ServerForm {
    /// A new entry, on a port no other entry uses.
    pub fn new(others: &[ServerConfig]) -> ServerForm {
        let mut f = ServerForm { id_follows_model: true, ..Default::default() };
        f.apply_preset(Preset::LlamaServer, free_port(others));
        f
    }

    pub fn edit(index: usize, cfg: &ServerConfig) -> ServerForm {
        ServerForm {
            editing: Some(index),
            cfg: cfg.clone(),
            args: join_args(&cfg.args),
            env: cfg.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n"),
            context_length: cfg.context_length.map(|n| n.to_string()).unwrap_or_default(),
            id_follows_model: false,
            confirm_remove: false,
        }
    }

    /// A new entry like `cfg` (same program and folder), on a free port, without id and model.
    fn copy_of(cfg: &ServerConfig, others: &[ServerConfig]) -> ServerForm {
        let mut f = ServerForm::edit(0, cfg);
        f.editing = None;
        f.id_follows_model = true;
        f.cfg.pinned = false;
        if let Some(old) = port_of(&f.cfg.base_url) {
            f.set_port(old, free_port(others));
        }
        f.cfg.id.clear();
        f.cfg.model.clear();
        f
    }

    fn apply_preset(&mut self, preset: Preset, port: u16) {
        let windows = cfg!(windows);
        let (command, args, kind) = match preset {
            Preset::LlamaServer => (
                if windows { "llama-server.exe" } else { "llama-server" },
                format!("-m model.gguf --alias MODEL --host 127.0.0.1 --port {port} -ngl 99"),
                Kind::Chat,
            ),
            Preset::Python => {
                (if windows { r".venv\Scripts\python.exe" } else { ".venv/bin/python" }, format!("server.py --host 127.0.0.1 --port {port}"), self.cfg.kind)
            }
        };
        self.cfg.command = command.into();
        self.args = args;
        if !self.cfg.model.is_empty() {
            self.args = self.args.replace("MODEL", &quote(&self.cfg.model));
        }
        self.cfg.kind = kind;
        self.cfg.base_url = format!("http://127.0.0.1:{port}/v1");
        self.cfg.health = format!("http://127.0.0.1:{port}/health");
    }

    /// Moves the server to another port: in its addresses and its arguments.
    fn set_port(&mut self, old: u16, new: u16) {
        let (o, n) = (format!(":{old}"), format!(":{new}"));
        for url in [&mut self.cfg.base_url, &mut self.cfg.health] {
            *url = replace_port(url, &o, &n);
        }
        let mut args = split_args(&self.args);
        for a in &mut args {
            if *a == old.to_string() {
                *a = new.to_string();
            } else if let Some((flag, value)) = a.split_once('=')
                && value == old.to_string()
            {
                *a = format!("{flag}={new}");
            }
        }
        self.args = join_args(&args);
    }

    /// The entry the form describes, or why it can't be saved.
    pub fn build(&self, others: &[ServerConfig]) -> Result<ServerConfig, String> {
        let mut cfg = self.cfg.clone();
        for s in [&mut cfg.id, &mut cfg.model, &mut cfg.command, &mut cfg.cwd, &mut cfg.base_url, &mut cfg.health, &mut cfg.api_key_file] {
            *s = s.trim().to_string();
        }
        cfg.args = split_args(&self.args);
        cfg.env.clear();
        for line in self.env.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!("Environment: \"{line}\" needs the form NAME=value"));
            };
            cfg.env.insert(k.trim().to_string(), v.to_string());
        }
        cfg.context_length = match self.context_length.trim() {
            "" => None,
            n => Some(n.parse().map_err(|_| "Context length must be a number of tokens".to_string())?),
        };
        if cfg.kind != Kind::Chat {
            cfg.context_length = None;
        }
        cfg.check()?;
        if others.iter().any(|o| o.id == cfg.id) {
            return Err(format!("Another server already has the id {}", cfg.id));
        }
        if others.iter().any(|o| o.model == cfg.model) {
            return Err(format!("Another server already serves the model {}", cfg.model));
        }
        Ok(cfg)
    }

    /// What looks wrong but doesn't keep it from being saved.
    fn warnings(&self, others: &[ServerConfig]) -> Vec<String> {
        let mut w = vec![];
        let cwd = self.cfg.cwd.trim();
        if !cwd.is_empty() && !Path::new(cwd).is_dir() {
            w.push(format!("The folder {cwd} doesn't exist."));
        }
        let command = self.cfg.command.trim();
        if command.contains('/') || command.contains('\\') {
            let p = Path::new(command);
            let p = if p.is_relative() && !cwd.is_empty() { Path::new(cwd).join(p) } else { p.to_path_buf() };
            if !p.is_file() {
                w.push(format!("The program {} doesn't exist.", p.display()));
            }
        }
        if let Some(port) = port_of(&self.cfg.base_url)
            && let Some(o) = others.iter().find(|o| port_of(&o.base_url) == Some(port))
        {
            w.push(format!("{} listens on port {port} too: only one of them can run at a time.", o.id));
        }
        if self.cfg.kind == Kind::Chat && self.args.contains("--alias MODEL") {
            w.push("Replace MODEL in the arguments with the model name (or leave out --alias).".into());
        }
        w
    }
}

/// The port of an `http://host:port/…` address.
fn port_of(url: &str) -> Option<u16> {
    let rest = url.split_once("://")?.1;
    let host_port = rest.split('/').next()?;
    host_port.rsplit_once(':')?.1.parse().ok()
}

fn replace_port(url: &str, old: &str, new: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            format!(
                "{scheme}://{}{path}",
                match host.strip_suffix(old) {
                    Some(h) => format!("{h}{new}"),
                    None => host.to_string(),
                }
            )
        }
        None => url.to_string(),
    }
}

/// One above the highest port the other entries use (8080 for the first).
fn free_port(others: &[ServerConfig]) -> u16 {
    others.iter().filter_map(|o| port_of(&o.base_url)).max().map_or(8080, |p| p.saturating_add(1))
}

/// Splits a command line into arguments: blanks separate, "…" and '…' keep together.
/// Backslashes are kept as they are (Windows paths).
pub fn split_args(line: &str) -> Vec<String> {
    let mut args = vec![];
    let mut cur = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(cur);
    }
    args
}

fn quote(a: &str) -> String {
    if !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'') {
        a.to_string()
    } else if a.contains('"') {
        format!("'{a}'")
    } else {
        format!("\"{a}\"")
    }
}

pub fn join_args(args: &[String]) -> String {
    args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

impl App {
    pub fn open_server_form(&mut self, index: Option<usize>) {
        self.s.server_form = Some(match index.and_then(|i| self.s.local_servers.get(i).map(|c| (i, c))) {
            Some((i, cfg)) => ServerForm::edit(i, cfg),
            None => ServerForm::new(&self.s.local_servers),
        });
    }

    fn pick_server_path(&mut self, field: PathField) {
        let Some(form) = &self.s.server_form else { return };
        let cwd = form.cfg.cwd.trim().to_string();
        self.spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if !cwd.is_empty() && Path::new(&cwd).is_dir() {
                dialog = dialog.set_directory(&cwd);
            }
            let path: Option<PathBuf> = match field {
                PathField::Folder => dialog.set_title("The server's folder").pick_folder(),
                PathField::Command => dialog.set_title("The server's program").pick_file(),
                PathField::ApiKeyFile => dialog.set_title("The file with the API key").pick_file(),
            };
            Event::ServerFormPath(field, path)
        });
    }

    /// Puts a chosen path in the form; inside the server's folder it is kept relative.
    pub fn server_form_path(&mut self, field: PathField, path: PathBuf) {
        let Some(form) = self.s.server_form.as_mut() else { return };
        let cwd = PathBuf::from(form.cfg.cwd.trim());
        let relative = |p: &Path| -> String {
            match p.strip_prefix(&cwd) {
                // a bare name would be looked for on PATH: keep a folder in it
                Ok(r) if !cwd.as_os_str().is_empty() && r.components().count() > 1 => r.display().to_string(),
                Ok(r) if !cwd.as_os_str().is_empty() && field == PathField::ApiKeyFile => r.display().to_string(),
                _ => p.display().to_string(),
            }
        };
        match field {
            PathField::Folder => form.cfg.cwd = path.display().to_string(),
            PathField::Command => form.cfg.command = relative(&path),
            PathField::ApiKeyFile => form.cfg.api_key_file = relative(&path),
        }
    }

    /// The dialog, above the settings.
    pub fn server_form_ui(&mut self, ctx: &egui::Context) {
        let Some(mut form) = self.s.server_form.take() else { return };
        let others: Vec<ServerConfig> = self.s.local_servers.iter().enumerate().filter(|(i, _)| Some(*i) != form.editing).map(|(_, c)| c.clone()).collect();
        let built = form.build(&others);
        let warnings = form.warnings(&others);
        let share_allowed = self.s.policy.shares(form.cfg.kind);
        let (mut save, mut start, mut close, mut remove) = (false, false, false, false);
        let mut pick = None;
        let modal = egui::Modal::new(egui::Id::new("local-server-form")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new(if form.editing.is_some() { "Change a local model server" } else { "Add a local model server" }).heading());
            ui.weak("A program on this computer that answers OpenAI's API for one model. The app starts it when the model is asked for and stops it when it has been idle.");
            ui.add_space(6.0);
            let max_height = (ctx.content_rect().height() - 200.0).max(160.0);
            egui::ScrollArea::vertical().id_salt("local-server-form-scroll").max_height(max_height).show(ui, |ui| {
                if form.editing.is_none() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Start from");
                        let port = port_of(&form.cfg.base_url).unwrap_or_else(|| free_port(&others));
                        if ui.small_button("llama-server").on_hover_text("llama.cpp's server for a GGUF chat model").clicked() {
                            form.apply_preset(Preset::LlamaServer, port);
                        }
                        if ui.small_button("Python server").on_hover_text("A server.py in a virtual environment (speech, image or video models)").clicked() {
                            form.apply_preset(Preset::Python, port);
                        }
                        for o in &others {
                            if ui.small_button(format!("Copy of {}", o.id)).on_hover_text("Same program and folder, another port").clicked() {
                                let kept = (form.cfg.model.clone(), form.cfg.id.clone(), form.id_follows_model);
                                form = ServerForm::copy_of(o, &others);
                                (form.cfg.model, form.cfg.id, form.id_follows_model) = kept;
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                egui::Grid::new("local-server-form-grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("Kind");
                    ui.horizontal(|ui| {
                        for k in Kind::ALL {
                            ui.radio_value(&mut form.cfg.kind, k, k.as_str());
                        }
                    });
                    ui.end_row();

                    ui.label("Model").on_hover_text("The name people choose it by, and the name the server answers to");
                    let before = form.cfg.model.clone();
                    ui.add(egui::TextEdit::singleline(&mut form.cfg.model).desired_width(f32::INFINITY).hint_text("e.g. gemma3-27b"));
                    if form.cfg.model != before {
                        if form.id_follows_model {
                            form.cfg.id = form.cfg.model.split_whitespace().collect::<Vec<_>>().join("-");
                        }
                        if !before.is_empty() {
                            // llama-server's --alias follows the name
                            let mut args = split_args(&form.args);
                            if let Some(i) = args.iter().position(|a| a == "--alias")
                                && args.get(i + 1) == Some(&before)
                            {
                                args[i + 1] = form.cfg.model.clone();
                                form.args = join_args(&args);
                            }
                        } else if form.args.contains("--alias MODEL") && !form.cfg.model.is_empty() {
                            form.args = form.args.replace("--alias MODEL", &format!("--alias {}", quote(&form.cfg.model)));
                        }
                    }
                    ui.end_row();

                    ui.label("Id").on_hover_text("A short name on this computer, for Start/Pin and agora-agent servers");
                    if ui.add(egui::TextEdit::singleline(&mut form.cfg.id).desired_width(f32::INFINITY)).changed() {
                        form.id_follows_model = false;
                    }
                    ui.end_row();

                    ui.label("Folder").on_hover_text("Where it runs; relative paths below are taken from here");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut form.cfg.cwd).desired_width(ui.available_width() - 70.0));
                        if ui.small_button("Choose…").clicked() {
                            pick = Some(PathField::Folder);
                        }
                    });
                    ui.end_row();

                    ui.label("Program");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut form.cfg.command).desired_width(ui.available_width() - 70.0))
                            .on_hover_text("A name alone is looked for on PATH; a path with a folder in it is taken from the folder above");
                        if ui.small_button("Choose…").clicked() {
                            pick = Some(PathField::Command);
                        }
                    });
                    ui.end_row();

                    ui.label("Arguments");
                    ui.add(egui::TextEdit::multiline(&mut form.args).desired_width(f32::INFINITY).desired_rows(2).font(egui::TextStyle::Monospace))
                        .on_hover_text("Separated by spaces; put \"…\" around one that holds spaces");
                    ui.end_row();

                    ui.label("Port");
                    ui.horizontal(|ui| {
                        let old = port_of(&form.cfg.base_url);
                        let mut port = old.unwrap_or(0);
                        if ui.add(egui::DragValue::new(&mut port).range(1..=65535)).on_hover_text("Changes the addresses below and the port in the arguments").changed()
                            && let Some(old) = old
                        {
                            form.set_port(old, port);
                        }
                        ui.weak("on 127.0.0.1");
                    });
                    ui.end_row();

                    ui.label("API address");
                    ui.add(egui::TextEdit::singleline(&mut form.cfg.base_url).desired_width(f32::INFINITY))
                        .on_hover_text("Where its OpenAI API begins, e.g. http://127.0.0.1:8080/v1 (only this computer)");
                    ui.end_row();

                    ui.label("Health check");
                    ui.add(egui::TextEdit::singleline(&mut form.cfg.health).desired_width(f32::INFINITY))
                        .on_hover_text("Answers 200 once the model is loaded");
                    ui.end_row();

                    ui.label("GPU memory");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut form.cfg.gpu_gb).range(0.0..=1024.0).speed(0.5).suffix(" GB"));
                        let budget = self.s.gpu_budget_gb;
                        if budget > 0.0 && form.cfg.gpu_gb > budget {
                            ui.colored_label(ui.visuals().warn_fg_color, format!("more than the budget ({budget:.0} GB)"));
                        } else {
                            ui.weak("what it takes while loaded");
                        }
                    });
                    ui.end_row();

                    ui.label("Stop when idle");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut form.cfg.idle_stop_minutes).range(0..=10_080).suffix(" min"));
                        ui.weak("0: never");
                    });
                    ui.end_row();

                    ui.label("Shared");
                    ui.add_enabled(share_allowed || form.cfg.shared, egui::Checkbox::new(&mut form.cfg.shared, "Offer it to the people of your Agora server"))
                        .on_disabled_hover_text("Your organization doesn't take this kind of model");
                    ui.end_row();
                });
                ui.add_space(4.0);
                egui::CollapsingHeader::new("More").id_salt("local-server-form-more").show(ui, |ui| {
                    egui::Grid::new("local-server-form-more-grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                        if form.cfg.kind == Kind::Chat {
                            ui.label("Context length");
                            ui.add(egui::TextEdit::singleline(&mut form.context_length).desired_width(120.0).hint_text("tokens"))
                                .on_hover_text("Told to the server, so long chats are cut to fit; empty: not told");
                            ui.end_row();
                        }
                        ui.label("At once");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut form.cfg.concurrency).range(1..=64));
                            ui.weak("requests; more wait");
                        });
                        ui.end_row();
                        ui.label("Start timeout");
                        ui.add(egui::DragValue::new(&mut form.cfg.start_timeout_seconds).range(5..=7200).suffix(" s"))
                            .on_hover_text("How long loading the model may take");
                        ui.end_row();
                        ui.label("Pinned");
                        ui.checkbox(&mut form.cfg.pinned, "Never stop it for being idle");
                        ui.end_row();
                        ui.label("API key file");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut form.cfg.api_key_file).desired_width(ui.available_width() - 70.0))
                                .on_hover_text("If the server wants a key: the file it is in (sent as Authorization: Bearer, only to this server)");
                            if ui.small_button("Choose…").clicked() {
                                pick = Some(PathField::ApiKeyFile);
                            }
                        });
                        ui.end_row();
                        ui.label("Environment");
                        ui.add(egui::TextEdit::multiline(&mut form.env).desired_width(f32::INFINITY).desired_rows(2).font(egui::TextStyle::Monospace).hint_text("NAME=value, one per line"));
                        ui.end_row();
                    });
                });
            });
            ui.add_space(6.0);
            if let Err(e) = &built {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            for w in &warnings {
                ui.colored_label(ui.visuals().warn_fg_color, w);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                save = ui.add_enabled(built.is_ok(), egui::Button::new("Save")).clicked();
                start = ui.add_enabled(built.is_ok(), egui::Button::new("Save and start")).on_hover_text("Saves it and starts it now, to see that it loads").clicked();
                close = ui.button("Cancel").clicked();
                if form.editing.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if form.confirm_remove {
                            if ui.button(RichText::new("Remove").color(ui.visuals().error_fg_color)).clicked() {
                                remove = true;
                            }
                            if ui.button("Keep it").clicked() {
                                form.confirm_remove = false;
                            }
                            ui.label("Remove this server?");
                        } else if ui.button("Remove…").on_hover_text("Takes it out of the list (and stops it); its files stay").clicked() {
                            form.confirm_remove = true;
                        }
                    });
                }
            });
        });
        if let Some(field) = pick {
            self.s.server_form = Some(form);
            self.pick_server_path(field);
            return;
        }
        if remove && let Some(i) = form.editing {
            if i < self.s.local_servers.len() {
                self.s.local_servers.remove(i);
            }
            self.s.local_server_error = None;
            self.apply_settings();
            return;
        }
        if (save || start)
            && let Ok(cfg) = built
        {
            let id = cfg.id.clone();
            match form.editing {
                Some(i) if i < self.s.local_servers.len() => self.s.local_servers[i] = cfg,
                _ => self.s.local_servers.push(cfg),
            }
            self.s.local_server_error = None;
            self.apply_settings();
            if start && let Err(e) = self.host.servers().start(&id) {
                self.s.local_server_error = Some(e);
            }
            return;
        }
        if close || modal.should_close() {
            return;
        }
        self.s.server_form = Some(form);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_round_trip() {
        let args = split_args(r#"-m "C:\models\big model.gguf" --alias 'say "hi"' --port 8085 "" -ngl 99"#);
        assert_eq!(args, vec!["-m", r"C:\models\big model.gguf", "--alias", r#"say "hi""#, "--port", "8085", "", "-ngl", "99"]);
        assert_eq!(split_args(&join_args(&args)), args);
        assert!(split_args("  ").is_empty());
    }

    #[test]
    fn port_moves_everywhere() {
        let mut f = ServerForm::new(&[]);
        assert_eq!(port_of(&f.cfg.base_url), Some(8080));
        f.args.push_str(" --other=8080 --threads 8");
        f.set_port(8080, 8091);
        assert_eq!(f.cfg.base_url, "http://127.0.0.1:8091/v1");
        assert_eq!(f.cfg.health, "http://127.0.0.1:8091/health");
        assert!(f.args.contains("--port 8091") && f.args.contains("--other=8091") && f.args.contains("--threads 8"), "{}", f.args);
    }

    #[test]
    fn new_entries_take_a_free_port_and_are_checked() {
        let mut taken = ServerConfig {
            id: "a".into(),
            model: "a".into(),
            command: "x".into(),
            base_url: "http://127.0.0.1:8085/v1".into(),
            health: "http://127.0.0.1:8085/health".into(),
            ..Default::default()
        };
        let f = ServerForm::new(std::slice::from_ref(&taken));
        assert_eq!(port_of(&f.cfg.base_url), Some(8086));
        let mut f = ServerForm::copy_of(&taken, std::slice::from_ref(&taken));
        assert!(f.build(std::slice::from_ref(&taken)).is_err(), "no id and model yet");
        f.cfg.id = "b".into();
        f.cfg.model = "a".into();
        assert!(f.build(std::slice::from_ref(&taken)).unwrap_err().contains("model a"));
        f.cfg.model = "b".into();
        f.env = "CUDA_VISIBLE_DEVICES=1\n".into();
        f.context_length = "32768".into();
        let cfg = f.build(std::slice::from_ref(&taken)).expect("valid");
        assert_eq!(cfg.env.get("CUDA_VISIBLE_DEVICES").map(String::as_str), Some("1"));
        assert_eq!(cfg.context_length, Some(32768));
        assert_eq!(port_of(&cfg.health), Some(8086));
        // editing keeps what isn't in the form's text fields
        taken.pinned = true;
        let e = ServerForm::edit(0, &taken);
        assert_eq!(e.build(&[]).expect("valid"), taken);
    }
}
