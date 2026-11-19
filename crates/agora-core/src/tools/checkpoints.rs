//! Undo for a model's file changes. Before `write_file` or `edit_file` changes a file, what it
//! held is kept here, by chat and answer; undoing an answer puts the files back as they were
//! before it (and before the answers after it in that chat). What commands change isn't kept.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// One change of one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Change {
    seq: u64,
    chat: String,
    message: String,
    path: String,
    /// the file holding what the file held before (`None`: there was no file)
    blob: Option<String>,
    /// what it held couldn't be kept (too large, unreadable)
    #[serde(default)]
    lost: bool,
}

/// What a file held before a change.
pub enum Before<'a> {
    Missing,
    Content(&'a [u8]),
    Unknown,
}

/// What undoing does to one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Restore {
    pub path: String,
    /// `None`: the file didn't exist and is removed
    pub content: Option<Vec<u8>>,
    /// its earlier content wasn't kept: left as it is
    pub lost: bool,
}

/// The files an answer changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Changed {
    pub message: String,
    pub paths: Vec<String>,
}

/// The kept changes of one project.
pub struct Checkpoints {
    dir: PathBuf,
}

static LOCK: Mutex<()> = Mutex::new(());

impl Checkpoints {
    pub fn new(dir: PathBuf) -> Checkpoints {
        Checkpoints { dir }
    }

    fn log(&self) -> PathBuf {
        self.dir.join("log.jsonl")
    }

    fn load(&self) -> Vec<Change> {
        let text = std::fs::read_to_string(self.log()).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn store(&self, changes: &[Change]) -> std::io::Result<()> {
        let mut text = String::new();
        for c in changes {
            text.push_str(&serde_json::to_string(c).unwrap_or_default());
            text.push('\n');
        }
        std::fs::write(self.log(), text)
    }

    /// Keeps what `path` held before `message` changes it. Only the first change of a file in
    /// an answer counts: that is the state undoing returns to.
    pub fn record(&self, chat: &str, message: &str, path: &str, before: Before) -> std::io::Result<()> {
        let _guard = LOCK.lock().expect("checkpoints");
        std::fs::create_dir_all(&self.dir)?;
        let changes = self.load();
        if changes.iter().any(|c| c.chat == chat && c.message == message && c.path == path) {
            return Ok(());
        }
        let seq = changes.iter().map(|c| c.seq).max().unwrap_or(0) + 1;
        let (blob, lost) = match before {
            Before::Missing => (None, false),
            Before::Unknown => (None, true),
            Before::Content(bytes) => {
                let name = format!("{seq}.bin");
                std::fs::write(self.dir.join(&name), bytes)?;
                (Some(name), false)
            }
        };
        let change = Change { seq, chat: chat.into(), message: message.into(), path: path.into(), blob, lost };
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(self.log())?;
        writeln!(file, "{}", serde_json::to_string(&change).unwrap_or_default())
    }

    /// The answers of `chat` that changed files, oldest first.
    pub fn changed(&self, chat: &str) -> Vec<Changed> {
        let _guard = LOCK.lock().expect("checkpoints");
        let mut out: Vec<Changed> = Vec::new();
        for c in self.load().into_iter().filter(|c| c.chat == chat) {
            match out.iter_mut().find(|m| m.message == c.message) {
                Some(m) => m.paths.push(c.path),
                None => out.push(Changed { message: c.message, paths: vec![c.path] }),
            }
        }
        out
    }

    /// The chat and answer that changed files last.
    pub fn latest(&self) -> Option<(String, String)> {
        let _guard = LOCK.lock().expect("checkpoints");
        self.load().into_iter().max_by_key(|c| c.seq).map(|c| (c.chat, c.message))
    }

    /// The first change of `message` in `chat` (everything from there on is undone with it).
    fn from(changes: &[Change], chat: &str, message: &str) -> Option<u64> {
        changes.iter().filter(|c| c.chat == chat && c.message == message).map(|c| c.seq).min()
    }

    /// What undoing `message` (and the later answers of its chat) does, file by file.
    pub fn plan(&self, chat: &str, message: &str) -> Vec<Restore> {
        let _guard = LOCK.lock().expect("checkpoints");
        let changes = self.load();
        let Some(first) = Self::from(&changes, chat, message) else { return vec![] };
        // per file, its earliest state in the range
        let mut by_path: BTreeMap<String, &Change> = BTreeMap::new();
        for c in changes.iter().filter(|c| c.chat == chat && c.seq >= first) {
            by_path.entry(c.path.clone()).or_insert(c);
        }
        by_path
            .into_values()
            .map(|c| match &c.blob {
                Some(name) => match std::fs::read(self.dir.join(name)) {
                    Ok(bytes) => Restore { path: c.path.clone(), content: Some(bytes), lost: false },
                    Err(_) => Restore { path: c.path.clone(), content: None, lost: true },
                },
                None => Restore { path: c.path.clone(), content: None, lost: c.lost },
            })
            .collect()
    }

    /// Drops what was kept for `message` and the later answers of its chat (after undoing).
    pub fn forget(&self, chat: &str, message: &str) {
        let _guard = LOCK.lock().expect("checkpoints");
        let changes = self.load();
        let Some(first) = Self::from(&changes, chat, message) else { return };
        let (gone, kept): (Vec<Change>, Vec<Change>) = changes.into_iter().partition(|c| c.chat == chat && c.seq >= first);
        for name in gone.iter().filter_map(|c| c.blob.as_ref()) {
            let _ = std::fs::remove_file(self.dir.join(name));
        }
        let _ = self.store(&kept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoing_returns_to_the_state_before_the_answer() {
        let dir = std::env::temp_dir().join(format!("agora-cp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cp = Checkpoints::new(dir.clone());
        // answer m1 edits a.rs twice and creates b.rs; m2 edits a.rs again; another chat edits c.rs
        cp.record("chat", "m1", "a.rs", Before::Content(b"one")).unwrap();
        cp.record("chat", "m1", "a.rs", Before::Content(b"two")).unwrap();
        cp.record("chat", "m1", "b.rs", Before::Missing).unwrap();
        cp.record("chat", "m2", "a.rs", Before::Content(b"three")).unwrap();
        cp.record("other", "x1", "c.rs", Before::Unknown).unwrap();
        assert_eq!(
            cp.changed("chat"),
            vec![Changed { message: "m1".into(), paths: vec!["a.rs".into(), "b.rs".into()] }, Changed { message: "m2".into(), paths: vec!["a.rs".into()] }]
        );
        assert_eq!(cp.plan("chat", "m2"), vec![Restore { path: "a.rs".into(), content: Some(b"three".to_vec()), lost: false }]);
        assert_eq!(
            cp.plan("chat", "m1"),
            vec![Restore { path: "a.rs".into(), content: Some(b"one".to_vec()), lost: false }, Restore { path: "b.rs".into(), content: None, lost: false }]
        );
        assert_eq!(cp.plan("other", "x1"), vec![Restore { path: "c.rs".into(), content: None, lost: true }]);
        cp.forget("chat", "m1");
        assert!(cp.changed("chat").is_empty() && cp.plan("chat", "m1").is_empty());
        assert_eq!(cp.changed("other").len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
