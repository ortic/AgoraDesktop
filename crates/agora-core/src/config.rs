//! Where the app keeps its settings, and the device token: in the OS keychain, or — where there
//! is none (a Linux session without a secret service, WSL) — in a file only the user can read.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// `AGORA_DESKTOP_HOME` puts everything in one folder (tests, a second profile).
    pub fn detect() -> Result<Paths> {
        if let Some(home) = std::env::var_os("AGORA_DESKTOP_HOME").filter(|h| !h.is_empty()) {
            let home = PathBuf::from(home);
            return Ok(Paths { config_dir: home.join("config"), data_dir: home.join("data") });
        }
        let dirs = directories::ProjectDirs::from("com", "ortic", "agora-desktop").context("no home directory")?;
        Ok(Paths { config_dir: dirs.config_dir().to_path_buf(), data_dir: dirs.data_local_dir().to_path_buf() })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// The profile of the browser the app drives (its own: not the person's everyday one).
    pub fn browser_profile(&self) -> PathBuf {
        self.data_dir.join("browser")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// The Agora server, e.g. `https://agora.example.com`.
    pub server: String,
    pub device_id: String,
    /// Who is signed in (shown before the server answers).
    pub user_name: String,
    pub user_email: String,
    /// The model new chats start with (id).
    pub model: String,
    /// The project folder open in the app.
    pub workspace: String,
    /// Folders opened before, newest first.
    pub recent_workspaces: Vec<String>,
    /// `dark`, `light` or `` (as the system).
    pub theme: String,
    /// The browser to drive (empty: Chrome, Edge or Chromium, whichever is found).
    pub browser_path: String,
    /// Run the automated browser without a window.
    pub browser_headless: bool,
    /// Windows: run dev containers through the Docker inside WSL instead of one on Windows.
    pub wsl: bool,
    /// The WSL distribution to use (empty: WSL's default).
    pub wsl_distro: String,
    /// Windows: start local connectors inside WSL as well.
    pub wsl_connectors: bool,
    /// The project (on the server) whose chats are shown and new chats belong to; empty: all chats.
    pub project: String,
    /// How the chat list is grouped: empty (by day), `project` or `none`.
    pub chat_group: String,
    /// The groups of the chat list folded away.
    pub chat_folded: Vec<String>,
    /// The folder on this computer that goes with a project: project id → path.
    pub project_folders: std::collections::BTreeMap<String, String>,
    /// Where Ollama listens (empty: `http://127.0.0.1:11434`).
    pub ollama_url: String,
    /// Start Ollama (`ollama serve`) when it doesn't answer at `ollama_url`; only an Ollama the
    /// app started is stopped by it.
    pub ollama_autostart: On,
    /// The `ollama` program (empty: on PATH or where its installer puts it).
    pub ollama_path: String,
    /// The Ollama models shared with the other people of the server, by name.
    pub shared_models: Vec<String>,
    /// Don't look for a new version of the app when it starts.
    pub no_update_check: bool,
    /// The GPU memory (GB) the local servers may use at once; 0: no limit.
    pub gpu_budget_gb: f64,
    /// Model servers the app starts when their model is asked for, and stops when idle.
    pub local_servers: Vec<crate::local_servers::ServerConfig>,
}

/// A setting that is on unless `config.toml` turns it off.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct On(pub bool);

impl Default for On {
    fn default() -> Self {
        On(true)
    }
}

impl Config {
    pub fn load(paths: &Paths) -> Config {
        fs::read_to_string(paths.config_file()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        fs::create_dir_all(&paths.config_dir)?;
        let tmp = paths.config_file().with_extension("toml.tmp");
        fs::write(&tmp, toml::to_string_pretty(self)?)?;
        fs::rename(&tmp, paths.config_file())?;
        Ok(())
    }

    /// The WSL setting as the tools take it.
    pub fn wsl(&self) -> Option<crate::tools::wsl::Wsl> {
        (self.wsl && crate::tools::wsl::available()).then(|| crate::tools::wsl::Wsl { distro: self.wsl_distro.clone(), connectors: self.wsl_connectors })
    }

    /// What this computer shares: of its Ollama, and its local servers.
    pub fn sharing(&self) -> crate::ollama::Sharing {
        crate::ollama::Sharing {
            url: self.ollama_url.clone(),
            models: self.shared_models.clone(),
            autostart: self.ollama_autostart.0,
            ollama_path: self.ollama_path.trim().to_string(),
            gpu_budget_gb: self.gpu_budget_gb,
            servers: self.local_servers.clone(),
        }
    }

    pub fn signed_in(&self) -> bool {
        !self.server.is_empty() && !self.device_id.is_empty()
    }

    /// Opening a folder while a project is chosen ties the two together on this computer.
    pub fn open_workspace(&mut self, path: &str) {
        if !self.project.is_empty() && !path.is_empty() {
            self.project_folders.insert(self.project.clone(), path.to_string());
        }
        self.workspace = path.to_string();
        self.recent_workspaces.retain(|p| p != path);
        if !path.is_empty() {
            self.recent_workspaces.insert(0, path.to_string());
            self.recent_workspaces.truncate(12);
        }
    }
}

/// `https://host/` → `https://host`; a bare host gets `https://`.
pub fn normalize_server(input: &str) -> String {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() || s.contains("://") { s.to_string() } else { format!("https://{s}") }
}

const KEYCHAIN_SERVICE: &str = "agora-desktop";

fn token_file(paths: &Paths) -> PathBuf {
    paths.config_dir.join("credentials")
}

fn entry(server: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, server).ok()
}

/// Stores the device token; returns where (`keychain` or the file's path).
pub fn store_token(paths: &Paths, server: &str, token: &str) -> Result<String> {
    if let Some(e) = entry(server)
        && e.set_password(token).is_ok()
        && e.get_password().ok().as_deref() == Some(token)
    {
        let _ = fs::remove_file(token_file(paths));
        return Ok("keychain".into());
    }
    fs::create_dir_all(&paths.config_dir)?;
    let file = token_file(paths);
    write_private(&file, token)?;
    Ok(file.display().to_string())
}

pub fn load_token(paths: &Paths, server: &str) -> Option<String> {
    if let Some(t) = entry(server).and_then(|e| e.get_password().ok()).filter(|t| !t.is_empty()) {
        return Some(t);
    }
    fs::read_to_string(token_file(paths)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

pub fn forget_token(paths: &Paths, server: &str) {
    if let Some(e) = entry(server) {
        let _ = e.delete_credential();
    }
    let _ = fs::remove_file(token_file(paths));
}

fn write_private(path: &Path, content: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(content.as_bytes())?;
    }
    #[cfg(not(unix))]
    fs::write(path, content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_autostart_is_on_unless_turned_off() {
        let c: Config = toml::from_str("ollama_url = \"\"").unwrap();
        assert!(c.ollama_autostart.0 && c.sharing().autostart);
        let c: Config = toml::from_str("ollama_autostart = false\nollama_path = \" /opt/ollama \"").unwrap();
        assert!(!c.sharing().autostart);
        assert_eq!(c.sharing().ollama_path, "/opt/ollama");
        assert!(toml::to_string(&Config::default()).unwrap().contains("ollama_autostart = true"));
    }

    #[test]
    fn servers() {
        assert_eq!(normalize_server(" agora.example.com/ "), "https://agora.example.com");
        assert_eq!(normalize_server("http://127.0.0.1:8790"), "http://127.0.0.1:8790");
        assert_eq!(normalize_server(""), "");
    }

    #[test]
    fn recent_workspaces_newest_first_once() {
        let mut c = Config::default();
        c.open_workspace("/a");
        c.open_workspace("/b");
        c.open_workspace("/a");
        assert_eq!(c.recent_workspaces, ["/a", "/b"]);
        assert_eq!(c.workspace, "/a");
        assert!(c.project_folders.is_empty());
        // with a project chosen, the folder is remembered for it
        c.project = "p1".into();
        c.open_workspace("/b");
        c.project = "p2".into();
        c.open_workspace("");
        assert_eq!(c.project_folders.get("p1").map(String::as_str), Some("/b"));
        assert_eq!(c.project_folders.len(), 1);
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }
}
