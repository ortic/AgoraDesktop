//! How the list of chats is grouped: pinned ones first, then by day or by project, as in the web app.

use std::collections::{HashMap, HashSet};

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

/// An entry of the list, with the chats of sub-agents shown under it.
pub struct Entry<'a> {
    pub chat: &'a ChatSummary,
    pub agents: Vec<&'a ChatSummary>,
}

/// What the list shows, and why.
pub struct View<'a> {
    /// see [`matches`]
    pub filter: &'a str,
    pub waiting: &'a HashSet<String>,
    /// the chat the person is in
    pub open: Option<&'a str>,
    pub searching: bool,
}

/// Whether a chat by itself matches the list's filter.
fn matches(c: &ChatSummary, filter: &str, waiting: &HashSet<String>) -> bool {
    match filter {
        "unread" => c.unread || c.answering || waiting.contains(&c.id),
        "pinned" => c.pinned,
        "scheduled" => c.schedule.as_ref().is_some_and(|s| s.is_object()),
        "waiting" => waiting.contains(&c.id),
        "answering" => c.answering,
        _ => true,
    }
}

/// The list's entries, as in the web app. The chats of sub-agents (and of theirs) sit under the chat
/// that started them. The filters about a chat's state go for every chat by itself: only the agents
/// that match show, and keep the chat above them in the list. Otherwise agents show while the person
/// is in one of the family, when they want attention, or when a search found them. An agent whose
/// chat isn't in the list is an entry itself. The open chat always stays.
pub fn entries<'a>(chats: &'a [ChatSummary], view: &View<'_>) -> Vec<Entry<'a>> {
    let by_id: HashMap<&str, &ChatSummary> = chats.iter().map(|c| (c.id.as_str(), c)).collect();
    let root = |mut c: &'a ChatSummary| {
        for _ in 0..20 {
            match c.parent_id.as_deref().and_then(|p| by_id.get(p)) {
                Some(parent) => c = parent,
                None => break,
            }
        }
        c
    };
    let each = matches!(view.filter, "unread" | "waiting" | "answering");
    let is_match = |c: &ChatSummary| matches(c, view.filter, view.waiting);
    let wanted = |c: &ChatSummary| view.searching || matches(c, "unread", view.waiting);
    let family = view.open.and_then(|o| by_id.get(o)).map(|c| root(c).id.as_str());
    let mut agents: HashMap<&str, Vec<&ChatSummary>> = HashMap::new();
    for c in chats {
        let top = root(c).id.as_str();
        if top != c.id && (view.open == Some(c.id.as_str()) || if each { is_match(c) } else { family == Some(top) || wanted(c) }) {
            agents.entry(top).or_default().push(c);
        }
    }
    chats
        .iter()
        .filter(|c| root(c).id == c.id)
        .filter_map(|chat| {
            let agents = agents.remove(chat.id.as_str()).unwrap_or_default();
            let shown = family == Some(chat.id.as_str()) || (each && !agents.is_empty()) || (is_match(chat) && (chat.parent_id.is_none() || wanted(chat)));
            shown.then_some(Entry { chat, agents })
        })
        .collect()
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
        // a3 was started by a1; the chat of x1 and x2 isn't in the list
        list.extend([agent("a1", "a", false), agent("a2", "a", true), agent("a3", "a1", false), agent("x1", "gone", true), agent("x2", "gone", false)]);
        let waiting = HashSet::from(["a3".to_string()]);
        let none = HashSet::new();
        let show = |filter: &str, waiting: &HashSet<String>, open: Option<&str>, searching: bool| {
            let line = |e: Entry<'_>| {
                let agents: Vec<_> = e.agents.iter().map(|a| a.id.as_str()).collect();
                if agents.is_empty() { e.chat.id.clone() } else { format!("{}({})", e.chat.id, agents.join(" ")) }
            };
            entries(&list, &View { filter, waiting, open, searching }).into_iter().map(line).collect::<Vec<_>>().join(" ")
        };
        // elsewhere: only the agents that want attention, also an agent's agent
        assert_eq!(show("", &none, Some("b"), false), "a(a2) b c d e f x1");
        assert_eq!(show("", &waiting, None, false), "a(a2 a3) b c d e f x1");
        // in the chat, or in one of its agents: all of them
        assert_eq!(show("", &none, Some("a"), false), "a(a1 a2 a3) b c d e f x1");
        assert_eq!(show("", &none, Some("a3"), false), "a(a1 a2 a3) b c d e f x1");
        // the filter goes for the agents too, also in the open chat; an open agent stays
        assert_eq!(show("unread", &none, None, false), "a(a2) x1");
        assert_eq!(show("unread", &none, Some("a"), false), "a(a2) x1");
        assert_eq!(show("unread", &none, Some("a1"), false), "a(a1 a2) x1");
        assert_eq!(show("waiting", &waiting, None, false), "a(a3)");
        assert_eq!(show("pinned", &waiting, None, false), "c");
        // a search shows all it found
        assert_eq!(show("", &none, None, true), "a(a1 a2 a3) b c d e f x1 x2");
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
