//! SVG sources of all icons (the set DbCraft draws, with the ones Agora Desktop adds), drawn on a 16×16 grid.
//!
//! Conventions: 1.5px strokes with round caps and joins, content kept inside
//! 1.5..14.5 so strokes have ~1px of breathing room, soft fills at 20–35%
//! opacity for "surfaces" and solid fills only for status glyphs. `$A` is the
//! primary and `$B` the secondary color; both become white in the monochrome
//! variant, which is tinted at draw time. Status glyphs (error, warning, ...)
//! cut their mark out with a mask so they work in both variants.

use super::Icon;

/// Semantic palette. Mid lightness and moderate saturation so every hue
/// reads on dark (#1e1f22) and light (#ffffff) backgrounds.
pub mod palette {
    pub const BLUE: &str = "#3d8fe0";
    pub const TEAL: &str = "#1fa596";
    pub const PURPLE: &str = "#9b6ce3";
    pub const ORANGE: &str = "#e8793a";
    pub const AMBER: &str = "#d99a1a";
    pub const YELLOW: &str = "#e8a910";
    pub const PINK: &str = "#de5b93";
    pub const GRAY: &str = "#8a919b";
    pub const CYAN: &str = "#159fc2";
    pub const INDIGO: &str = "#6f7ee8";
    pub const GREEN: &str = "#36a85f";
    pub const RED: &str = "#e2504a";
    pub const GOLD: &str = "#e0aa1c";
    pub const STEEL: &str = "#6d97cf";
    pub const SLATE: &str = "#8090a8";
    pub const FOLDER: &str = "#d7a23a";
}

pub struct Def {
    pub name: &'static str,
    pub body: &'static str,
    /// Semantic colors (`$A`, `$B`); `None` for monochrome-only icons.
    pub colors: Option<(&'static str, &'static str)>,
}

const fn mono(name: &'static str, body: &'static str) -> Def {
    Def { name, body, colors: None }
}

const fn color(name: &'static str, a: &'static str, b: &'static str, body: &'static str) -> Def {
    Def { name, body, colors: Some((a, b)) }
}

// Shared shapes, spliced into several icons.
macro_rules! doc_outline {
    () => {
        r#"<path d="M8 14.25H4.25a1 1 0 0 1-1-1V2.75a1 1 0 0 1 1-1h5l3.5 3.5V8" stroke="$A"/><path d="M9.25 1.75v2.5a1 1 0 0 0 1 1h2.5" stroke="$A"/>"#
    };
}
macro_rules! plus_badge {
    () => {
        r#"<path d="M12.25 9.75v4.5M10 12h4.5" stroke="$B"/>"#
    };
}
macro_rules! badge_square {
    () => {
        r#"<rect x="2" y="2" width="12" height="12" rx="3" stroke="$A" fill="$A" fill-opacity=".18"/>"#
    };
}
macro_rules! badge_square_solid {
    () => {
        r#"<rect x="2" y="2" width="12" height="12" rx="3" stroke="$A" fill="$A" fill-opacity=".45"/>"#
    };
}
macro_rules! key_shape {
    () => {
        r#"<circle cx="5" cy="8" r="2.75" stroke="$A" fill="$A" fill-opacity=".25"/><path d="M7.75 8h6.25M12.5 8v2.5M10.25 8v1.75" stroke="$A"/>"#
    };
}
macro_rules! eye_shape {
    () => {
        r#"<path d="M1.75 8S4 3.75 8 3.75 14.25 8 14.25 8 12 12.25 8 12.25 1.75 8 1.75 8z" stroke="$A" fill="$A" fill-opacity=".15"/><circle cx="8" cy="8" r="1.9" fill="$A"/>"#
    };
}
macro_rules! cube {
    ($fill:literal) => {
        concat!(
            r#"<path d="M8 1.75l5.5 2.9v6.7L8 14.25l-5.5-2.9v-6.7z" stroke="$A" fill="$A" fill-opacity=""#,
            $fill,
            r#""/><path d="M2.75 4.8L8 7.6l5.25-2.8M8 7.6v6.4" stroke="$A"/>"#
        )
    };
}

use palette::*;

pub fn def(icon: Icon) -> Def {
    match icon {
        Icon::Connect => color(
            "connect",
            BLUE,
            BLUE,
            r#"<path d="M6.25 2v3.75M9.75 2v3.75" stroke="$A"/><path d="M4.25 5.75h7.5v2.5a3.75 3.75 0 0 1-7.5 0z" stroke="$A" fill="$A" fill-opacity=".25"/><path d="M8 12v2.25" stroke="$A"/>"#,
        ),
        Icon::Disconnect => color(
            "disconnect",
            GRAY,
            RED,
            r#"<path d="M5.25 1.75v3.5M8.25 1.75v3.5" stroke="$A"/><path d="M3.25 5.25h7v2.25a3.5 3.5 0 0 1-7 0z" stroke="$A" fill="$A" fill-opacity=".2"/><path d="M6.75 11v3.25" stroke="$A"/><path d="M10.5 10.5l3.25 3.25M13.75 10.5l-3.25 3.25" stroke="$B"/>"#,
        ),
        Icon::Execute => color(
            "execute",
            GREEN,
            GREEN,
            r#"<path d="M4.75 3.3v9.4a.9.9 0 0 0 1.37.77l7.5-4.7a.9.9 0 0 0 0-1.54l-7.5-4.7a.9.9 0 0 0-1.37.77z" stroke="$A" fill="$A" stroke-width="1"/>"#,
        ),
        Icon::Stop => color("stop", RED, RED, r#"<rect x="3.25" y="3.25" width="9.5" height="9.5" rx="2.25" fill="$A"/>"#),
        Icon::Open => mono(
            "open",
            r#"<path d="M1.75 12V4a1.25 1.25 0 0 1 1.25-1.25h3l1.5 1.5h4.5A1.25 1.25 0 0 1 13.25 5.5V7" stroke="$A"/><path d="M1.9 12.6l1.7-4.5a1.25 1.25 0 0 1 1.17-.8h8.95a.75.75 0 0 1 .7 1.02l-1.55 4.13a1.25 1.25 0 0 1-1.17.8H2.6a.75.75 0 0 1-.7-.65z" stroke="$A" fill="$A" fill-opacity=".2"/>"#,
        ),
        Icon::Save => mono(
            "save",
            r#"<path d="M2.25 3.25a1 1 0 0 1 1-1h7.6l2.9 2.9v7.6a1 1 0 0 1-1 1H3.25a1 1 0 0 1-1-1z" stroke="$A"/><path d="M5 2.25v3h5v-3" stroke="$A"/><path d="M4.75 13.75V9.5h6.5v4.25" stroke="$A" fill="$A" fill-opacity=".25"/>"#,
        ),
        Icon::Refresh => mono("refresh", r#"<path d="M13.25 8a5.25 5.25 0 1 1-1.54-3.71" stroke="$A"/><path d="M12.25 1.75v3h-3" stroke="$A"/>"#),
        Icon::Search => mono("search", r#"<circle cx="7" cy="7" r="4.5" stroke="$A"/><path d="M10.4 10.4l3.6 3.6" stroke="$A"/>"#),
        Icon::Settings => mono(
            "settings",
            r#"<path d="M6.40 3.74L6.79 2.02L9.21 2.02L9.60 3.74L9.88 3.86L11.37 2.92L13.08 4.63L12.14 6.12L12.26 6.40L13.98 6.79L13.98 9.21L12.26 9.60L12.14 9.88L13.08 11.37L11.37 13.08L9.88 12.14L9.60 12.26L9.21 13.98L6.79 13.98L6.40 12.26L6.12 12.14L4.63 13.08L2.92 11.37L3.86 9.88L3.74 9.60L2.02 9.21L2.02 6.79L3.74 6.40L3.86 6.12L2.92 4.63L4.63 2.92L6.12 3.86z" stroke="$A" stroke-width="1.25"/><circle cx="8" cy="8" r="2" stroke="$A"/>"#,
        ),
        Icon::History => mono(
            "history",
            r#"<path d="M2.75 8a5.25 5.25 0 1 0 1.54-3.71" stroke="$A"/><path d="M3.75 1.75v3h3" stroke="$A"/><path d="M8 5.5V8l1.75 1.25" stroke="$A"/>"#,
        ),
        Icon::Copy => mono(
            "copy",
            r#"<rect x="5.25" y="5.25" width="8.5" height="8.5" rx="1.5" stroke="$A" fill="$A" fill-opacity=".15"/><path d="M10.75 5V3.75a1.5 1.5 0 0 0-1.5-1.5h-5.5a1.5 1.5 0 0 0-1.5 1.5v5.5a1.5 1.5 0 0 0 1.5 1.5H5" stroke="$A"/>"#,
        ),
        Icon::Folder => color(
            "folder",
            FOLDER,
            FOLDER,
            r#"<path d="M1.75 4a1.25 1.25 0 0 1 1.25-1.25h3l1.5 1.5h5.5A1.25 1.25 0 0 1 14.25 5.5v6.75a1.25 1.25 0 0 1-1.25 1.25H3a1.25 1.25 0 0 1-1.25-1.25z" stroke="$A" fill="$A" fill-opacity=".45"/><path d="M1.75 6.75h12.5" stroke="$A"/>"#,
        ),
        Icon::FolderOpen => color(
            "folder-open",
            FOLDER,
            FOLDER,
            r#"<path d="M1.75 12V4a1.25 1.25 0 0 1 1.25-1.25h3l1.5 1.5h4.5A1.25 1.25 0 0 1 13.25 5.5V7" stroke="$A"/><path d="M1.9 12.6l1.7-4.5a1.25 1.25 0 0 1 1.17-.8h8.95a.75.75 0 0 1 .7 1.02l-1.55 4.13a1.25 1.25 0 0 1-1.17.8H2.6a.75.75 0 0 1-.7-.65z" stroke="$A" fill="$A" fill-opacity=".5"/>"#,
        ),
        Icon::Error => color(
            "error",
            RED,
            RED,
            r##"<mask id="m"><rect width="16" height="16" fill="#fff"/><path d="M5.9 5.9l4.2 4.2M10.1 5.9l-4.2 4.2" stroke="#000"/></mask><circle cx="8" cy="8" r="6.5" fill="$A" mask="url(#m)"/>"##,
        ),
        Icon::Warning => color(
            "warning",
            AMBER,
            AMBER,
            r##"<mask id="m"><rect width="16" height="16" fill="#fff"/><path d="M8 6v3.25" stroke="#000"/><circle cx="8" cy="11.6" r=".95" fill="#000"/></mask><path d="M6.84 2.55a1.33 1.33 0 0 1 2.32 0l5.6 9.8a1.33 1.33 0 0 1-1.16 2H2.4a1.33 1.33 0 0 1-1.16-2z" fill="$A" mask="url(#m)"/>"##,
        ),
        Icon::Info => color(
            "info",
            BLUE,
            BLUE,
            r##"<mask id="m"><rect width="16" height="16" fill="#fff"/><path d="M8 7.25v4" stroke="#000"/><circle cx="8" cy="4.9" r=".95" fill="#000"/></mask><circle cx="8" cy="8" r="6.5" fill="$A" mask="url(#m)"/>"##,
        ),
        Icon::Success => color(
            "success",
            GREEN,
            GREEN,
            r##"<mask id="m"><rect width="16" height="16" fill="#fff"/><path d="M5.1 8.2l2 2 3.8-4.1" stroke="#000"/></mask><circle cx="8" cy="8" r="6.5" fill="$A" mask="url(#m)"/>"##,
        ),
        Icon::Lock => mono(
            "lock",
            r#"<rect x="3" y="7" width="10" height="7.25" rx="1.75" stroke="$A" fill="$A" fill-opacity=".2"/><path d="M5.25 7V5.25a2.75 2.75 0 0 1 5.5 0V7" stroke="$A"/><path d="M8 10v1.5" stroke="$A"/>"#,
        ),
        Icon::Close => mono("close", r#"<path d="M4.25 4.25l7.5 7.5M11.75 4.25l-7.5 7.5" stroke="$A"/>"#),
        Icon::ChevronRight => mono("chevron-right", r#"<path d="M6.25 3.5 10.75 8l-4.5 4.5" stroke="$A"/>"#),
        Icon::ChevronDown => mono("chevron-down", r#"<path d="M3.5 6.25 8 10.75l4.5-4.5" stroke="$A"/>"#),
        Icon::Plus => mono("plus", r#"<path d="M8 3v10M3 8h10" stroke="$A"/>"#),
        Icon::Minus => mono("minus", r#"<path d="M3 8h10" stroke="$A"/>"#),
        Icon::Sun => mono(
            "sun",
            r#"<circle cx="8" cy="8" r="2.75" stroke="$A" fill="$A" fill-opacity=".25"/><path d="M12.60 8.00L14.25 8.00M11.25 11.25L12.42 12.42M8.00 12.60L8.00 14.25M4.75 11.25L3.58 12.42M3.40 8.00L1.75 8.00M4.75 4.75L3.58 3.58M8.00 3.40L8.00 1.75M11.25 4.75L12.42 3.58" stroke="$A"/>"#,
        ),
        Icon::Moon => mono("moon", r#"<path d="M13.5 9.75A5.75 5.75 0 1 1 6.25 2.5a4.6 4.6 0 0 0 7.25 7.25z" stroke="$A" fill="$A" fill-opacity=".2"/>"#),
        Icon::Output => {
            mono("output", r#"<rect x="1.75" y="2.25" width="12.5" height="11.5" rx="2" stroke="$A"/><path d="M4.5 6 6.5 7.75 4.5 9.5M8 10h3.5" stroke="$A"/>"#)
        }
        Icon::Text => mono("text", r#"<path d="M2.5 3.5h11M2.5 6.5h11M2.5 9.5h11M2.5 12.5h6.5" stroke="$A"/>"#),
        Icon::Log => mono(
            "log",
            r#"<circle cx="2.9" cy="4" r="1" fill="$A"/><circle cx="2.9" cy="8" r="1" fill="$A"/><circle cx="2.9" cy="12" r="1" fill="$A"/><path d="M6 4h7.75M6 8h7.75M6 12h5" stroke="$A"/>"#,
        ),
        Icon::Edit => mono(
            "edit",
            r#"<path d="M10.5 2.75a1.77 1.77 0 0 1 2.5 2.5L5.5 12.75 2.25 13.75l1-3.25z" stroke="$A" fill="$A" fill-opacity=".15"/><path d="M9.25 4l2.75 2.75" stroke="$A"/>"#,
        ),
        Icon::Trash => mono(
            "trash",
            r#"<path d="M2.25 4.25h11.5M6.25 4.25V2.75h3.5v1.5" stroke="$A"/><path d="M3.75 4.25l.7 8.6a1.25 1.25 0 0 0 1.25 1.15h4.6a1.25 1.25 0 0 0 1.25-1.15l.7-8.6" stroke="$A" fill="$A" fill-opacity=".15"/><path d="M6.6 7v4M9.4 7v4" stroke="$A"/>"#,
        ),
        Icon::Star => color(
            "star",
            GOLD,
            GOLD,
            r#"<path d="M8 1.9l1.85 3.85 4.2.55-3.08 2.92.78 4.18L8 11.35 4.25 13.4l.78-4.18L1.95 6.3l4.2-.55z" stroke="$A" fill="$A" fill-opacity=".35"/>"#,
        ),
        Icon::Sparkle => color(
            "sparkle",
            PURPLE,
            BLUE,
            r#"<path d="M6.75 3.5c.45 2.9 1.6 4.05 4.5 4.5-2.9.45-4.05 1.6-4.5 4.5-.45-2.9-1.6-4.05-4.5-4.5 2.9-.45 4.05-1.6 4.5-4.5z" stroke="$A" fill="$A" fill-opacity=".35"/><path d="M12.25 1.75c.2 1.15.6 1.55 1.75 1.75-1.15.2-1.55.6-1.75 1.75-.2-1.15-.6-1.55-1.75-1.75 1.15-.2 1.55-.6 1.75-1.75z" stroke="$B" stroke-width="1" fill="$B"/>"#,
        ),
        Icon::Terminal => color(
            "terminal",
            SLATE,
            GREEN,
            r#"<rect x="1.75" y="2.75" width="12.5" height="10.5" rx="1.5" stroke="$A" fill="$A" fill-opacity=".2"/><path d="M4.5 6.25 6.75 8 4.5 9.75" stroke="$B"/><path d="M8.25 10.25h3" stroke="$A"/>"#,
        ),
        Icon::Globe => color(
            "globe",
            BLUE,
            BLUE,
            r#"<circle cx="8" cy="8" r="6.25" stroke="$A" fill="$A" fill-opacity=".2"/><path d="M1.75 8h12.5M8 1.75c-2 2-2.25 4-2.25 6.25S6 12.25 8 14.25c2-2 2.25-4 2.25-6.25S10 3.75 8 1.75z" stroke="$A"/>"#,
        ),
        Icon::Plug => color(
            "plug",
            PURPLE,
            PURPLE,
            r#"<path d="M5.75 1.75v3M10.25 1.75v3" stroke="$A"/><path d="M3.75 4.75h8.5v2.5a4.25 4.25 0 0 1-8.5 0z" stroke="$A" fill="$A" fill-opacity=".25"/><path d="M8 11.5v2.75" stroke="$A"/>"#,
        ),
        Icon::Container => color(
            "container",
            CYAN,
            CYAN,
            r#"<path d="M8 1.75 13.75 4.75v6.5L8 14.25 2.25 11.25v-6.5z" stroke="$A" fill="$A" fill-opacity=".2"/><path d="M2.25 4.75 8 7.75l5.75-3M8 7.75v6.5" stroke="$A"/>"#,
        ),
        Icon::Send => {
            mono("send", r#"<path d="M14.25 1.75 1.75 6.25 7 9l2.75 5.25z" stroke="$A" fill="$A" fill-opacity=".25"/><path d="M14.25 1.75 7 9" stroke="$A"/>"#)
        }
        Icon::Chat => mono(
            "chat",
            r#"<path d="M2.75 3.75a1 1 0 0 1 1-1h8.5a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1H7l-3 2.5v-2.5h-.25a1 1 0 0 1-1-1z" stroke="$A" fill="$A" fill-opacity=".15"/>"#,
        ),
        Icon::User => {
            mono("user", r#"<circle cx="8" cy="5.25" r="2.75" stroke="$A"/><path d="M2.75 13.75c.5-2.75 2.5-4.25 5.25-4.25s4.75 1.5 5.25 4.25" stroke="$A"/>"#)
        }
        Icon::Laptop => mono(
            "laptop",
            r#"<rect x="2.75" y="3.25" width="10.5" height="7" rx="1" stroke="$A" fill="$A" fill-opacity=".15"/><path d="M1.5 12.75h13" stroke="$A"/>"#,
        ),
        Icon::SignOut => mono("sign-out", r#"<path d="M6.25 2.75h-2.5a1 1 0 0 0-1 1v8.5a1 1 0 0 0 1 1h2.5M10.25 5l3 3-3 3M13 8H6.5" stroke="$A"/>"#),
    }
}
