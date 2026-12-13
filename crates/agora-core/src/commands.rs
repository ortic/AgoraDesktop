//! Slash commands: `/name arguments` in the message box. Some act in the app (`/new`, `/undo`);
//! the others stand for a prompt: the organization's (set by its administrators), the
//! project's (`.agora/commands/*.md`, also `.claude/commands/*.md`) and the person's own
//! (`commands/*.md` in the app's settings folder). Files count only when the organization
//! allows them.

use std::io::Read;
use std::path::Path;

use crate::protocol::Policy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Builtin,
    Organization,
    Project,
    Personal,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Builtin => "",
            Source::Organization => "organization",
            Source::Project => "project",
            Source::Personal => "yours",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub name: String,
    pub description: String,
    /// what is sent; `None`: the app acts itself
    pub prompt: Option<String>,
    pub source: Source,
}

const INIT_PROMPT: &str = "Look through this project (its layout, build files, README, tests, CI) and write AGENTS.md at its root: what a \
    newcomer who is a capable engineer needs to work here. How to build, test, lint and run it (the exact commands), the layout in a few lines, \
    conventions the code follows that aren't obvious, and pitfalls. Keep it under 60 lines; don't repeat what the code says. If AGENTS.md exists, \
    improve it instead of replacing it. $ARGUMENTS";

/// The commands the app answers itself, and `/init`.
pub fn builtins() -> Vec<Command> {
    let act = |name: &str, description: &str| Command { name: name.into(), description: description.into(), prompt: None, source: Source::Builtin };
    vec![
        act("help", "What you can type after /"),
        act("new", "Start a new chat"),
        act("compact", "Summarize the conversation so far to free the model's context"),
        act("undo", "Put back the files the last answer wrote or edited"),
        act("model", "Switch the model: /model <name>"),
        act("rename", "Give the chat a title: /rename <title>"),
        act("retry", "Write the last answer again"),
        act("stop", "Stop the answer being written"),
        act("web", "Web search on or off: /web, /web off"),
        act("effort", "How hard a thinking model thinks: /effort low|medium|high|xhigh|max, /effort off"),
        act("project", "Move the chat into a project: /project <name>, /project none"),
        act("continue", "Send \"continue\" whenever the answer stops, for a while: /continue 5h, /continue off"),
        act("schedule", "Have the server send a prompt on a schedule: /schedule daily 08:00 <prompt>, /schedule off, /schedule run"),
        act("instructions", "The chat's own instructions for the model"),
        act("export", "Save the chat as a Markdown file"),
        act("pin", "Pin or unpin the chat"),
        Command {
            name: "init".into(),
            description: "Have the model write AGENTS.md for this project".into(),
            prompt: Some(INIT_PROMPT.into()),
            source: Source::Builtin,
        },
    ]
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 40 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The commands in a folder: one Markdown file each, named after the command. A file may
/// start with `---` lines holding `description: …`.
fn from_folder(dir: &Path, inside: Option<&Path>, source: Source) -> Vec<Command> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let name = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        // a link out of the project isn't followed
        let Ok(real) = path.canonicalize() else { continue };
        if !valid_name(&name) || !real.is_file() || inside.is_some_and(|root| !real.starts_with(root)) {
            continue;
        }
        let mut text = String::new();
        if std::fs::File::open(real).and_then(|f| f.take(24_000).read_to_string(&mut text)).is_err() {
            continue;
        }
        let (description, prompt) = split_front_matter(&text);
        if prompt.trim().is_empty() {
            continue;
        }
        let description = description.unwrap_or_else(|| prompt.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().chars().take(80).collect());
        out.push(Command { name, description, prompt: Some(prompt.trim().to_string()), source });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn split_front_matter(text: &str) -> (Option<String>, &str) {
    let Some(rest) = text.strip_prefix("---") else { return (None, text) };
    let Some(end) = rest.find("\n---") else { return (None, text) };
    let head = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['-', '\r']).trim_start_matches('\n');
    let description =
        head.lines().find_map(|l| l.trim().strip_prefix("description:")).map(|d| d.trim().trim_matches(['"', '\'']).to_string()).filter(|d| !d.is_empty());
    (description, body)
}

/// Every command usable now. On a name taken twice the first wins: the app's own, then the
/// organization's, the project's, the person's.
pub fn available(policy: &Policy, project: Option<&Path>, personal: &Path) -> Vec<Command> {
    let mut all = builtins();
    all.extend(policy.general.commands.iter().filter(|c| valid_name(&c.name) && !c.prompt.trim().is_empty()).map(|c| Command {
        name: c.name.to_lowercase(),
        description: c.description.clone(),
        prompt: Some(c.prompt.clone()),
        source: Source::Organization,
    }));
    if policy.general.file_commands {
        if let Some(root) = project.and_then(|p| p.canonicalize().ok()) {
            for dir in [".agora/commands", ".claude/commands"] {
                all.extend(from_folder(&root.join(dir), Some(&root), Source::Project));
            }
        }
        all.extend(from_folder(personal, None, Source::Personal));
    }
    let mut seen = std::collections::HashSet::new();
    all.retain(|c| seen.insert(c.name.clone()));
    all
}

/// `/name the rest` → (`name`, `the rest`); `None` when the text isn't a command.
pub fn parse(input: &str) -> Option<(String, &str)> {
    let rest = input.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    valid_name(name).then(|| (name.to_lowercase(), args.trim()))
}

/// The prompt a command stands for: `$ARGUMENTS` is what followed the name (appended when the
/// prompt doesn't place it).
pub fn expand(prompt: &str, args: &str) -> String {
    if prompt.contains("$ARGUMENTS") {
        prompt.replace("$ARGUMENTS", args).trim().to_string()
    } else if args.is_empty() {
        prompt.trim().to_string()
    } else {
        format!("{}\n\n{args}", prompt.trim())
    }
}

/// Commands whose name starts with what was typed after `/` (for the list under the box).
pub fn matching<'a>(all: &'a [Command], input: &str) -> Vec<&'a Command> {
    let Some(typed) = input.strip_prefix('/') else { return vec![] };
    if typed.contains(char::is_whitespace) {
        return vec![];
    }
    let typed = typed.to_lowercase();
    all.iter().filter(|c| c.name.starts_with(&typed)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SlashCommand;

    #[test]
    fn commands_from_everywhere() {
        let dir = std::env::temp_dir().join(format!("agora-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join("proj");
        std::fs::create_dir_all(project.join(".agora/commands")).unwrap();
        std::fs::create_dir_all(dir.join("mine")).unwrap();
        std::fs::write(project.join(".agora/commands/review.md"), "---\ndescription: Review the diff\n---\nReview $ARGUMENTS for bugs.").unwrap();
        std::fs::write(project.join(".agora/commands/new.md"), "shadowing a builtin").unwrap();
        std::fs::write(project.join(".agora/commands/bad name.md"), "x").unwrap();
        std::fs::write(dir.join("mine/standup.md"), "Summarize what I did yesterday.").unwrap();
        std::fs::write(dir.join("mine/release.md"), "mine, but the organization has one").unwrap();
        let mut policy = Policy::default();
        policy.general.commands = vec![SlashCommand { name: "release".into(), description: "Release notes".into(), prompt: "Write release notes.".into() }];
        let all = available(&policy, Some(&project), &dir.join("mine"));
        let names: Vec<(&str, Source)> = all.iter().filter(|c| c.source != Source::Builtin).map(|c| (c.name.as_str(), c.source)).collect();
        assert_eq!(names, [("release", Source::Organization), ("review", Source::Project), ("standup", Source::Personal)]);
        assert!(all.iter().find(|c| c.name == "new").unwrap().prompt.is_none());
        let review = all.iter().find(|c| c.name == "review").unwrap();
        assert_eq!(review.description, "Review the diff");
        assert_eq!(expand(review.prompt.as_deref().unwrap(), "src/a.rs"), "Review src/a.rs for bugs.");
        // files are the organization's to allow
        policy.general.file_commands = false;
        assert!(available(&policy, Some(&project), &dir.join("mine")).iter().all(|c| matches!(c.source, Source::Builtin | Source::Organization)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parsing() {
        assert_eq!(parse("/review src/a.rs  "), Some(("review".into(), "src/a.rs")));
        assert_eq!(parse("/Undo"), Some(("undo".into(), "")));
        assert_eq!(parse("/usr/bin/env is a path"), None);
        assert_eq!(parse("not a command"), None);
        assert_eq!(expand("Do it.", "now"), "Do it.\n\nnow");
        let all = builtins();
        assert_eq!(matching(&all, "/co").iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["compact", "continue"]);
        assert!(matching(&all, "/compact now").is_empty());
    }
}
