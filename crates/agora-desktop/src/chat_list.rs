//! How the list of chats is grouped: pinned ones first, then by day or by project, as in the web app.

use agora_core::api::ChatSummary;
use chrono::{DateTime, Local, NaiveDate};

/// The ways to group: as kept in the settings, and as shown.
pub const GROUPINGS: [(&str, &str); 3] = [("", "Day"), ("project", "Project"), ("none", "Don't group")];

/// Chats under one heading.
pub struct Group<'a> {
    /// what the settings keep when it is folded
    pub key: String,
    /// empty: no heading
    pub label: String,
    /// the project a new chat can be started in from the heading
    pub project: Option<String>,
    pub chats: Vec<&'a ChatSummary>,
}

/// `chats` (newest first) in groups. Projects come in the order of their latest chat, the chats
/// without one last.
pub fn group<'a>(chats: &[&'a ChatSummary], by: &str, today: NaiveDate) -> Vec<Group<'a>> {
    let mut out: Vec<Group<'a>> = Vec::new();
    let mut add = |key: String, label: &str, project: Option<&str>, c: &'a ChatSummary| match out.iter_mut().find(|g| g.key == key) {
        Some(g) => g.chats.push(c),
        None => out.push(Group { key, label: label.to_string(), project: project.map(String::from), chats: vec![c] }),
    };
    let (pinned, rest): (Vec<&ChatSummary>, Vec<&ChatSummary>) = chats.iter().partition(|c| c.pinned);
    for c in &pinned {
        add("pinned".into(), "Pinned", None, c);
    }
    match by {
        "project" => {
            let (within, without): (Vec<&ChatSummary>, Vec<&ChatSummary>) = rest.into_iter().partition(|c| c.project_id.is_some());
            for c in within {
                let id = c.project_id.as_deref().unwrap_or_default();
                add(format!("project:{id}"), c.project.as_deref().unwrap_or("Project"), Some(id), c);
            }
            for c in without {
                add("project:none".into(), "No project", None, c);
            }
        }
        // a heading only to set the others apart from the pinned ones
        "none" => {
            for c in rest {
                add("all".into(), if pinned.is_empty() { "" } else { "Other chats" }, None, c);
            }
        }
        _ => {
            for c in rest {
                let day = day_of(&c.updated_at, today);
                add(format!("day:{day}"), &day, None, c);
            }
        }
    }
    out
}

/// The chats that are entries of their own: not those of sub-agents, which sit under the chat that
/// started them (see [`agents_of`]). `matches` is the list's filter; a chat one of whose agents
/// matches it stays, so that the agent can be shown.
pub fn top_level(chats: &[ChatSummary], matches: impl Fn(&ChatSummary) -> bool) -> Vec<&ChatSummary> {
    chats
        .iter()
        .filter(|c| c.parent_id.is_none())
        .filter(|c| matches(c) || chats.iter().any(|k| k.parent_id.as_deref() == Some(c.id.as_str()) && matches(k)))
        .collect()
}

/// The sub-agents' chats shown under `parent`: all of them while the person is in that chat or in
/// one of them (`open`), else only those that want attention (answering, unread, waiting).
pub fn agents_of<'a>(chats: &'a [ChatSummary], parent: &str, open: Option<&str>, attention: impl Fn(&ChatSummary) -> bool) -> Vec<&'a ChatSummary> {
    let own = |c: &&ChatSummary| c.parent_id.as_deref() == Some(parent);
    let here = open == Some(parent) || chats.iter().filter(own).any(|c| open == Some(c.id.as_str()));
    chats.iter().filter(own).filter(|c| here || attention(c)).collect()
}

fn day_of(updated_at: &str, today: NaiveDate) -> String {
    let Ok(at) = DateTime::parse_from_rfc3339(updated_at) else { return "Earlier".into() };
    let day = at.with_timezone(&Local).date_naive();
    match (today - day).num_days() {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=7 => "Previous 7 days".into(),
        8..=30 => "Previous 30 days".into(),
        _ => day.format("%B %Y").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, project: Option<&str>, pinned: bool, updated_at: &str) -> ChatSummary {
        ChatSummary {
            id: id.into(),
            pinned,
            project_id: project.map(String::from),
            project: project.map(|p| format!("Project {p}")),
            updated_at: updated_at.into(),
            ..Default::default()
        }
    }

    fn shown(chats: &[ChatSummary], by: &str) -> Vec<(String, String)> {
        let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        let refs: Vec<&ChatSummary> = chats.iter().collect();
        group(&refs, by, today).into_iter().map(|g| (g.label, g.chats.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(" "))).collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    // (noon in UTC, away from midnight in most time zones)
    fn chats() -> Vec<ChatSummary> {
        vec![
            chat("a", None, false, "2026-12-23T12:00:00Z"),
            chat("b", Some("2"), false, "2026-12-22T12:00:00Z"),
            chat("c", Some("1"), true, "2026-12-20T12:00:00Z"),
            chat("d", Some("1"), false, "2026-12-18T12:00:00Z"),
            chat("e", Some("2"), false, "2026-12-01T12:00:00Z"),
            chat("f", None, false, "2026-10-05T12:00:00Z"),
        ]
    }

    #[test]
    fn sub_agents_sit_under_their_chat() {
        let agent = |id: &str, parent: &str, unread: bool| ChatSummary { id: id.into(), parent_id: Some(parent.into()), unread, ..Default::default() };
        let mut list = chats();
        list.extend([agent("a1", "a", false), agent("a2", "a", true), agent("x1", "gone", true)]);
        let ids = |v: Vec<&ChatSummary>| v.iter().map(|c| c.id.as_str()).collect::<Vec<_>>().join(" ");
        // never entries of their own; one whose chat isn't in the list isn't shown at all
        assert_eq!(ids(top_level(&list, |_| true)), "a b c d e f");
        // a filter keeps the chat one of whose agents matches
        assert_eq!(ids(top_level(&list, |c| c.unread)), "a");
        let attention = |c: &ChatSummary| c.unread || c.answering;
        // elsewhere: only the agents that want attention
        assert_eq!(ids(agents_of(&list, "a", Some("b"), attention)), "a2");
        assert_eq!(ids(agents_of(&list, "a", None, attention)), "a2");
        // in the chat, or in one of its agents: all of them
        assert_eq!(ids(agents_of(&list, "a", Some("a"), attention)), "a1 a2");
        assert_eq!(ids(agents_of(&list, "a", Some("a1"), attention)), "a1 a2");
        assert_eq!(ids(agents_of(&list, "b", Some("b"), attention)), "");
    }

    #[test]
    fn by_project_the_latest_first_and_those_without_last() {
        assert_eq!(shown(&chats(), "project"), pairs(&[("Pinned", "c"), ("Project 2", "b e"), ("Project 1", "d"), ("No project", "a f")]));
    }

    #[test]
    fn by_day() {
        let expected = [("Pinned", "c"), ("Today", "a"), ("Yesterday", "b"), ("Previous 7 days", "d"), ("Previous 30 days", "e"), ("October 2026", "f")];
        assert_eq!(shown(&chats(), ""), pairs(&expected));
    }

    #[test]
    fn ungrouped_only_the_pinned_ones_are_set_apart() {
        assert_eq!(shown(&chats(), "none"), pairs(&[("Pinned", "c"), ("Other chats", "a b d e f")]));
        assert_eq!(shown(&chats()[..2], "none"), pairs(&[("", "a b")]));
    }
}
