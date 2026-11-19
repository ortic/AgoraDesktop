//! `collect_files`: what a model needs to know about a task, in one call. Given the words and
//! identifiers the task is about (and files that certainly matter), it ranks the project's
//! files by how much they have to do with it and returns the layout, the ranking, and the
//! content of the most relevant files: whole when small, the matching regions otherwise.
//! That replaces the usual round of listing, searching and reading file after file.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::protocol::glob;

/// Files that are never worth showing.
const NOISE: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "Cargo.lock", "composer.lock", "poetry.lock", "Gemfile.lock", "go.sum"];
const NOISE_ENDS: &[&str] = &[".min.js", ".min.css", ".map", ".svg", ".lock", ".snap"];
/// Words of a task description that say nothing about where to look.
const COMMON: &[&str] = &[
    "about", "after", "again", "also", "because", "before", "being", "between", "change", "check", "code", "could", "does", "doesn", "each", "every", "file",
    "files", "find", "from", "have", "into", "just", "make", "need", "needs", "only", "please", "project", "should", "some", "than", "that", "their", "them",
    "then", "there", "these", "they", "this", "what", "when", "where", "which", "while", "with", "without", "work", "would", "your",
];

pub const DEFAULT_BUDGET: usize = 80_000;
pub const MAX_BUDGET: usize = 140_000;
/// A file up to this size is shown whole.
const WHOLE: usize = 12_000;
/// What is shown of a larger file: the regions that match.
const EXCERPT: usize = 6_000;
const CONTEXT_LINES: usize = 8;
pub const MAX_READ: usize = 30;

/// What to look for, and how much each term counts.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// (term, weight): the model's own terms weigh more than words taken from its sentence
    pub terms: Vec<(String, f64)>,
    /// files, folders or globs that certainly matter
    pub paths: Vec<String>,
    pub budget: usize,
}

impl Request {
    pub fn from_input(input: &Value) -> Request {
        let list = |key: &str| -> Vec<String> {
            input[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        };
        let mut terms: Vec<(String, f64)> = Vec::new();
        let mut add = |t: &str, w: f64| {
            if t.chars().count() >= 2 && !terms.iter().any(|(x, _)| x.eq_ignore_ascii_case(t)) && terms.len() < 16 {
                terms.push((t.to_string(), w));
            }
        };
        for t in list("terms") {
            add(&t, 3.0);
        }
        // the sentence itself names things too: identifiers, file names, the rarer words
        for word in input["query"].as_str().unwrap_or_default().split(|c: char| !(c.is_ascii_alphanumeric() || "_./-".contains(c))) {
            let word = word.trim_matches(|c: char| ".-/".contains(c));
            let named = word.contains('_') || word.contains('.') || word.contains('/') || word.chars().skip(1).any(|c| c.is_ascii_uppercase());
            if word.len() >= 3 && named {
                add(word, 2.0);
            } else if word.len() >= 4 && !COMMON.contains(&word.to_lowercase().as_str()) && !word.chars().all(|c| c.is_ascii_digit()) {
                add(word, 1.0);
            }
        }
        Request {
            terms,
            paths: list("paths").into_iter().map(|p| p.trim_start_matches("./").trim_start_matches("/workspace/").to_string()).collect(),
            budget: input["maxChars"].as_u64().map_or(DEFAULT_BUDGET, |n| (n as usize).clamp(8_000, MAX_BUDGET)),
        }
    }
}

/// A file and why it ranks where it does.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub path: String,
    pub score: f64,
    /// named in `paths`
    pub pinned: bool,
    /// (term, matching lines)
    pub hits: Vec<(String, u32)>,
}

fn noise(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    NOISE.contains(&name) || NOISE_ENDS.iter().any(|e| name.ends_with(e))
}

/// A file name without its extension and the usual test markers (`login_test.rs`, `login.spec.ts` → `login`).
fn stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let base = name.split('.').next().unwrap_or(name).to_lowercase();
    base.trim_start_matches("test_").trim_end_matches("_test").trim_end_matches("_tests").trim_end_matches("_spec").to_string()
}

/// Ranks `files` for the request. `counts`: per term, the lines of each file that contain it.
pub fn rank(req: &Request, files: &[String], counts: &[HashMap<String, u32>]) -> Vec<Ranked> {
    let mut out: Vec<Ranked> = Vec::new();
    for path in files.iter().filter(|p| !noise(p)) {
        let lower = path.to_lowercase();
        let pinned = req.paths.iter().any(|p| {
            let p = p.trim_end_matches('/');
            path == p || path.starts_with(&format!("{p}/")) || (p.contains('*') && glob(p, path))
        });
        let mut score = 0.0;
        let mut hits = Vec::new();
        for ((term, weight), found) in req.terms.iter().zip(counts) {
            if let Some(n) = found.get(path).copied().filter(|n| *n > 0) {
                // more matches count, with less and less weight
                score += weight * (1.0 + (n as f64).ln().min(3.0));
                hits.push((term.clone(), n));
            }
            // a file named after the term is about it
            if lower.contains(&term.to_lowercase()) {
                score += weight * 4.0;
            }
        }
        if pinned || score > 0.0 {
            out.push(Ranked { path: path.clone(), score, pinned, hits });
        }
    }
    let by_rank =
        |a: &Ranked, b: &Ranked| b.pinned.cmp(&a.pinned).then(b.score.total_cmp(&a.score)).then(a.path.len().cmp(&b.path.len())).then(a.path.cmp(&b.path));
    out.sort_by(by_rank);
    // what belongs to the best files comes along: their tests, their counterparts in other folders
    let best: Vec<String> = out.iter().take(5).map(|r| r.path.clone()).collect();
    let leaders: Vec<String> = best.iter().map(|p| stem(p)).filter(|s| s.len() >= 3).collect();
    for path in files.iter().filter(|p| !noise(p) && !best.contains(p)) {
        if leaders.contains(&stem(path)) {
            match out.iter_mut().find(|r| &r.path == path) {
                Some(r) => r.score += 2.0,
                None => out.push(Ranked { path: path.clone(), score: 2.0, pinned: false, hits: vec![] }),
            }
        }
    }
    out.sort_by(by_rank);
    out
}

/// The project's folders with their number of files (two levels), as a few lines.
pub fn layout(files: &[String]) -> String {
    let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut top: Vec<&str> = Vec::new();
    for f in files {
        let parts: Vec<&str> = f.split('/').collect();
        match parts.len() {
            1 => top.push(f),
            2 => *dirs.entry(format!("{}/", parts[0])).or_default() += 1,
            _ => *dirs.entry(format!("{}/{}/", parts[0], parts[1])).or_default() += 1,
        }
    }
    let mut lines: Vec<String> = dirs.iter().take(70).map(|(d, n)| format!("{d}  ({n} file{})", if *n == 1 { "" } else { "s" })).collect();
    if dirs.len() > 70 {
        lines.push(format!("… and {} more folders", dirs.len() - 70));
    }
    if !top.is_empty() {
        let shown: Vec<&str> = top.iter().take(40).copied().collect();
        lines.push(format!("at the root: {}{}", shown.join(", "), if top.len() > 40 { ", …" } else { "" }));
    }
    lines.join("\n")
}

fn numbered(lines: &[&str], from: usize, to: usize) -> String {
    let mut s = String::new();
    for (i, line) in lines.iter().enumerate().take(to).skip(from) {
        let line: String = if line.chars().count() > 400 { line.chars().take(400).collect::<String>() + " […]" } else { line.to_string() };
        s.push_str(&format!("{:>6}\t{line}\n", i + 1));
    }
    s
}

/// The regions of a file around the lines that contain a term, at most `max` characters.
fn excerpts(text: &str, terms: &[(String, f64)], max: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let lowered: Vec<String> = terms.iter().map(|(t, _)| t.to_lowercase()).collect();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let l = line.to_lowercase();
        if lowered.iter().any(|t| l.contains(t)) {
            let (from, to) = (i.saturating_sub(CONTEXT_LINES), (i + CONTEXT_LINES + 1).min(lines.len()));
            match ranges.last_mut() {
                Some(last) if from <= last.1 => last.1 = to,
                _ => ranges.push((from, to)),
            }
        }
    }
    if ranges.is_empty() {
        // nothing matches (a file that came along by its name): its beginning
        ranges.push((0, lines.len().min(60)));
    }
    let mut s = String::new();
    for (n, (from, to)) in ranges.iter().enumerate() {
        let piece = numbered(&lines, *from, *to);
        if s.len() + piece.len() > max {
            s.push_str(&format!("     …\t[{} more matching regions: read_file shows them]\n", ranges.len() - n));
            break;
        }
        if n > 0 {
            s.push_str("     …\n");
        }
        s.push_str(&piece);
    }
    s
}

/// Puts the answer together. `contents`: the text of the files that were read (the first
/// ones of `ranked`).
pub fn render(req: &Request, files: &[String], ranked: &[Ranked], contents: &HashMap<String, String>) -> String {
    let mut out = format!("Project: {} files.\n{}\n", files.len(), layout(files));
    if ranked.is_empty() {
        out.push_str(&format!(
            "\nNothing in the project matches {}. Try other words (identifiers as they are written in the code), or look around with list_files.",
            req.terms.iter().map(|(t, _)| format!("\"{t}\"")).collect::<Vec<_>>().join(", ")
        ));
        return out;
    }
    let why = |r: &Ranked| {
        let mut parts: Vec<String> = r.hits.iter().map(|(t, n)| format!("{t}×{n}")).collect();
        if r.pinned {
            parts.insert(0, "asked for".into());
        }
        if parts.is_empty() { "belongs to a file above".to_string() } else { parts.join(", ") }
    };
    out.push_str(&format!("\n{} files have to do with it. Most relevant first:\n", ranked.len()));
    for r in ranked.iter().take(40) {
        out.push_str(&format!("  {}  ({})\n", r.path, why(r)));
    }
    if ranked.len() > 40 {
        out.push_str(&format!("  … and {} more\n", ranked.len() - 40));
    }
    let mut shown = 0;
    for r in ranked {
        let left = req.budget.saturating_sub(out.len());
        if left < 1_500 {
            break;
        }
        let Some(text) = contents.get(&r.path) else { continue };
        let total = text.lines().count();
        let body = if text.len() <= WHOLE.min(left) || (r.pinned && text.len() <= (3 * WHOLE).min(left)) {
            let lines: Vec<&str> = text.lines().collect();
            (format!("whole, {total} lines"), numbered(&lines, 0, lines.len()))
        } else {
            (format!("matching regions of {total} lines"), excerpts(text, &req.terms, EXCERPT.min(left)))
        };
        out.push_str(&format!("\n=== {} ({}) ===\n{}", r.path, body.0, body.1));
        shown += 1;
    }
    let rest = ranked.len().saturating_sub(shown);
    if rest > 0 {
        out.push_str(&format!("\n[{shown} files shown, {rest} only listed above: read_file shows any of them.]"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terms_come_from_the_list_and_the_sentence() {
        let r = Request::from_input(&json!({
            "query": "Why does the login session expire too early? See check_session in auth/session.rs and SessionStore.",
            "terms": ["expires_at", "Session"],
            "paths": ["./tests/login.rs"]
        }));
        let names: Vec<&str> = r.terms.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(&names[..2], ["expires_at", "Session"]);
        for t in ["login", "session", "expire", "early", "check_session", "auth/session.rs", "SessionStore"] {
            assert!(names.iter().any(|n| n.eq_ignore_ascii_case(t)) || t == "session", "{t} missing from {names:?}");
        }
        assert!(!names.contains(&"does") && !names.contains(&"the"));
        assert_eq!(r.terms.iter().find(|(t, _)| t == "check_session").unwrap().1, 2.0);
        assert_eq!(r.paths, ["tests/login.rs"]);
        assert_eq!(r.budget, DEFAULT_BUDGET);
    }

    #[test]
    fn ranking_and_rendering() {
        let files: Vec<String> =
            ["src/auth/session.rs", "src/auth/mod.rs", "src/main.rs", "tests/session_test.rs", "docs/readme.md", "Cargo.lock", "src/billing.rs"]
                .iter()
                .map(|s| s.to_string())
                .collect();
        let req = Request { terms: vec![("expires_at".into(), 3.0), ("billing".into(), 1.0)], paths: vec!["docs/".into()], budget: 20_000 };
        let counts = vec![
            HashMap::from([("src/auth/session.rs".to_string(), 6), ("src/auth/mod.rs".to_string(), 1), ("Cargo.lock".to_string(), 9)]),
            HashMap::from([("src/billing.rs".to_string(), 2), ("src/main.rs".to_string(), 1)]),
        ];
        let ranked = rank(&req, &files, &counts);
        let order: Vec<&str> = ranked.iter().map(|r| r.path.as_str()).collect();
        // asked for first; then by matches; the test of the best file comes along; lock files never
        assert_eq!(order, ["docs/readme.md", "src/auth/session.rs", "src/billing.rs", "src/auth/mod.rs", "tests/session_test.rs", "src/main.rs"]);
        let long: String = (1..=2000).map(|i| if i == 450 { "    let expires_at = now + ttl;\n".to_string() } else { format!("// line {i}\n") }).collect();
        let contents = HashMap::from([
            ("docs/readme.md".to_string(), "# Sessions\nThey expire.\n".to_string()),
            ("src/auth/session.rs".to_string(), long),
            ("src/billing.rs".to_string(), "fn billing() {}\n".to_string()),
        ]);
        let text = render(&req, &files, &ranked, &contents);
        assert!(
            text.starts_with("Project: 7 files.\ndocs/  (1 file)\nsrc/  (2 files)\nsrc/auth/  (2 files)\ntests/  (1 file)\nat the root: Cargo.lock\n"),
            "{text}"
        );
        assert!(text.contains("  src/auth/session.rs  (expires_at×6)\n"));
        assert!(text.contains("=== docs/readme.md (whole, 2 lines) ===\n     1\t# Sessions\n"));
        assert!(text.contains("=== src/auth/session.rs (matching regions of 2000 lines) ===\n   442\t// line 442\n"));
        assert!(text.contains("   450\t    let expires_at = now + ttl;\n") && !text.contains("// line 470"));
        assert!(text.ends_with("[3 files shown, 3 only listed above: read_file shows any of them.]"));
        // nothing found: say so, with the layout
        let none = render(&req, &files, &[], &HashMap::new());
        assert!(none.contains("Nothing in the project matches \"expires_at\", \"billing\""));
    }
}
