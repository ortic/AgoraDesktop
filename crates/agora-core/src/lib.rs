//! Agora Desktop without its window: signing in to an Agora server, the connection the server
//! sends tool calls over, and the tools themselves (code in dev containers, a browser, local
//! connectors). The server decides what this computer may do for a model: see [`protocol::Policy`].

pub mod api;
pub mod bridge;
pub mod commands;
pub mod config;
pub mod local_servers;
pub mod ollama;
pub mod ollama_server;
pub mod protocol;
pub mod ssh_bridge;
pub mod tools;
pub mod update;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The kind of computer, as the server shows it in the list of devices.
pub fn platform() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// This computer's name.
pub fn device_name() -> String {
    for var in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(n) = std::env::var(var)
            && !n.trim().is_empty()
        {
            return n.trim().to_string();
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::process::Command::new("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "This computer".into())
}
