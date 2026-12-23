//! What the server and the app tell each other (JSON, camelCase), mirroring Agora's
//! `desktop.rs`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What this person's app may do, as their administrators decided.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Policy {
    pub desktop: bool,
    pub general: General,
    /// Code development in dev containers, when granted.
    pub code: Option<CodePolicy>,
    /// Browser automation, when granted.
    pub browser: Option<BrowserPolicy>,
    /// The SSH bridge, when granted (see [`crate::ssh_bridge`]).
    pub bridge: Option<BridgePolicy>,
    pub connectors: Vec<Connector>,
    /// May work in a cloud environment on the server instead of on this computer.
    pub cloud: bool,
    /// May share models of the Ollama on this computer with the other people of the server.
    pub share_models: bool,
    /// Which kinds of models may be shared besides chat models (`speech`, `image`, `video`).
    /// A server that doesn't send it takes chat models only, and only those are announced to it.
    pub share_kinds: Vec<String>,
}

impl Policy {
    /// Whether a model of this kind may be shared with the people of the server.
    pub fn shares(&self, kind: crate::local_servers::Kind) -> bool {
        self.share_models && (kind == crate::local_servers::Kind::Chat || self.share_kinds.iter().any(|k| k == kind.as_str()))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct General {
    pub max_tool_calls: u32,
    pub tool_timeout_secs: u64,
    pub subagents: bool,
    /// the organization's slash commands
    pub commands: Vec<SlashCommand>,
    /// may commands come from files of the project and the person?
    pub file_commands: bool,
}

/// `/name` stands for `prompt`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub prompt: String,
}

impl Default for General {
    fn default() -> Self {
        General { max_tool_calls: 60, tool_timeout_secs: 600, subagents: true, commands: vec![], file_commands: true }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CodePolicy {
    /// Allowed images (`*` matches any run of characters; empty: any).
    pub images: Vec<String>,
    pub default_image: String,
    pub network: bool,
    /// `ask` or `auto`
    pub approval: String,
    pub command_timeout_secs: u64,
}

impl Default for CodePolicy {
    fn default() -> Self {
        CodePolicy {
            images: vec![],
            default_image: "mcr.microsoft.com/devcontainers/base:ubuntu".into(),
            network: true,
            approval: "ask".into(),
            command_timeout_secs: 300,
        }
    }
}

impl CodePolicy {
    pub fn image_allowed(&self, image: &str) -> bool {
        self.images.iter().all(|p| p.trim().is_empty()) || image == self.default_image || self.images.iter().any(|p| glob(p.trim(), image))
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserPolicy {
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub approval: String,
}

impl BrowserPolicy {
    /// Whether the browser may be at `url` (http and https, and `about:blank`).
    pub fn url_allowed(&self, url: &str) -> Result<(), String> {
        if url == "about:blank" {
            return Ok(());
        }
        let u = url::Url::parse(url).map_err(|_| "that isn't a URL".to_string())?;
        if !matches!(u.scheme(), "http" | "https") {
            return Err("only http and https pages can be opened".into());
        }
        let host = u.host_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
        let covers = |list: &[String]| {
            list.iter()
                .map(|d| d.trim().trim_start_matches("*.").to_ascii_lowercase())
                .filter(|d| !d.is_empty())
                .any(|d| host == d || host.ends_with(&format!(".{d}")))
        };
        if covers(&self.blocked_domains) {
            return Err(format!("{host} is blocked by your organization"));
        }
        if self.allowed_domains.iter().any(|d| !d.trim().is_empty()) && !covers(&self.allowed_domains) {
            return Err(format!("{host} isn't among the sites your organization allows"));
        }
        Ok(())
    }
}

/// The SSH bridge: commands on hosts this computer reaches, while the person has it open.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BridgePolicy {
    /// Allowed hosts, by the name ssh is given (`*` matches any run of characters; empty: any).
    pub hosts: Vec<String>,
    /// `ask` or `auto`
    pub approval: String,
}

impl BridgePolicy {
    /// Whether commands may go to `host` (`user@host` or `host`).
    pub fn host_allowed(&self, host: &str) -> bool {
        let host = host.trim();
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h).to_ascii_lowercase();
        self.hosts.iter().all(|p| p.trim().is_empty()) || self.hosts.iter().any(|p| glob(&p.trim().to_ascii_lowercase(), &host))
    }
}

/// A local connector the administrators defined: an MCP server this app starts or reaches.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Connector {
    pub id: String,
    pub name: String,
    /// `mcp_stdio` or `mcp_http`
    pub kind: String,
    pub description: Option<String>,
    pub config: Value,
    pub tools: Vec<String>,
    pub approval: String,
}

/// `*` matches any run of characters.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// A tool call from the server.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub id: String,
    #[serde(default)]
    pub chat_id: String,
    #[serde(default)]
    pub message_id: String,
    /// `code`, `browser`, `connector` or `bridge`
    pub feature: String,
    #[serde(default)]
    pub connector_id: Option<String>,
    pub tool: String,
    #[serde(default)]
    pub input: Value,
    /// `ask`: the person confirms first; `auto`
    #[serde(default)]
    pub approval: String,
}

/// A tool of a local connector, as its MCP server describes it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
}

/// What the app asks for with a message: the tools of this computer the answer may use.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Wanted {
    pub code: bool,
    pub browser: bool,
    pub connectors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceInfo>,
    /// the code tools act in the person's cloud environment on the server, not here
    pub cloud: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub name: String,
    pub image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// the project's instructions for models (AGENTS.md or CLAUDE.md) and the person's own
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// the project's notes from earlier sessions (`.agora/memory.md`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_reads_what_the_server_sends() {
        let p: Policy = serde_json::from_str(
            r#"{"desktop":true,"general":{"maxToolCalls":40,"toolTimeoutSecs":120},
                "code":{"images":["node:*"],"defaultImage":"x","network":false,"approval":"auto","commandTimeoutSecs":60},
                "connectors":[{"id":"1","name":"Notes","kind":"mcp_stdio","config":{"command":"notes-mcp"},"tools":[],"approval":"ask"}]}"#,
        )
        .unwrap();
        assert!(p.desktop && p.browser.is_none());
        let code = p.code.unwrap();
        assert!(!code.network && code.image_allowed("node:22") && !code.image_allowed("python:3"));
        assert_eq!(p.connectors[0].config["command"], "notes-mcp");
    }

    #[test]
    fn bridge_hosts() {
        let any = BridgePolicy::default();
        assert!(any.host_allowed("root@anything"));
        let some = BridgePolicy { hosts: vec!["*.example.ts.net".into(), "Web-*".into()], approval: "ask".into() };
        assert!(some.host_allowed("deploy@db.example.ts.net") && some.host_allowed("web-1"));
        assert!(!some.host_allowed("db") && !some.host_allowed("web-1@evil.example"));
    }

    #[test]
    fn browser_sites() {
        let b = BrowserPolicy { allowed_domains: vec!["example.com".into()], blocked_domains: vec!["ads.example.com".into()], approval: "ask".into() };
        assert!(b.url_allowed("https://www.example.com/x").is_ok());
        assert!(b.url_allowed("https://ads.example.com/").is_err());
        assert!(b.url_allowed("https://other.org/").is_err());
        assert!(b.url_allowed("file:///etc/passwd").is_err());
        assert!(b.url_allowed("about:blank").is_ok());
    }
}
