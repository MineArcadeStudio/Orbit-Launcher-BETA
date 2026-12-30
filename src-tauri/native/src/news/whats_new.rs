//! The first start of a new version: its artwork, then its section of CHANGELOG.md (ui/whatsnew.slint).
//! Once per version (`"whats-new"` in native-news.json holds the last one seen), so a beta and the release
//! after it each get theirs. New players get the setup instead.

use std::cell::RefCell;
use std::sync::Arc;

use slint::{ComponentHandle, Global, ModelRc, VecModel};

use super::updates::current_version;
use crate::ctx::App;
use crate::{AppWindow, NoteRow, WhatsNew};

const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

type Then = Box<dyn FnOnce(&AppWindow)>;
thread_local! {
    /// While it's showing or about to: what waits for it.
    static WAITING: RefCell<Option<Vec<Then>>> = const { RefCell::new(None) };
}

/// This version's section: what's between its heading and the next version's.
fn section(version: &str) -> Option<String> {
    let mut lines = CHANGELOG.lines().map(str::trim_end).skip_while(|l| l.strip_prefix("## v") != Some(version));
    lines.next()?;
    Some(lines.take_while(|l| !l.starts_with("## ")).collect::<Vec<_>>().join("\n"))
}

/// Headings, "**Title.** What it means." list items, and paragraphs, as plain text.
fn rows(section: &str) -> Vec<NoteRow> {
    // One line each first: they're wrapped in the file.
    let mut parts: Vec<String> = Vec::new();
    let mut open = false;
    for line in section.lines() {
        let t = line.trim();
        if t.is_empty() {
            open = false;
        } else if t.starts_with("- ") || t.starts_with('#') || !open {
            parts.push(t.into());
            open = !t.starts_with('#');
        } else if let Some(last) = parts.last_mut() {
            last.push(' ');
            last.push_str(t);
        }
    }
    let row = |kind: &str, title: &str, text: &str| NoteRow { kind: kind.into(), title: super::feed::plain(title).trim().into(), text: super::feed::plain(text).trim().into() };
    parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if p.starts_with('#') {
                return row("h", p.trim_start_matches('#'), "");
            }
            if let Some(item) = p.strip_prefix("- ") {
                return match item.strip_prefix("**").and_then(|r| r.split_once("**")) {
                    // "**News** has its own tab": one sentence, so it stays one
                    Some((title, text)) if title.ends_with(['.', '!', '?', ':']) || text.is_empty() => row("item", title.trim_end_matches(['.', ':']), text),
                    _ => row("item", "", item),
                };
            }
            row(if i == 0 { "lead" } else { "p" }, "", p)
        })
        .collect()
}

/// This version's notes, then those of the betas before it: not everyone had each one.
fn notes(version: &str) -> Vec<NoteRow> {
    let mut all = section(version).map(|s| rows(&s)).unwrap_or_default();
    if let Some((base, n)) = version.split_once("-beta.").and_then(|(v, n)| Some((v, n.parse::<u32>().ok()?))) {
        for n in (1..n).rev() {
            let Some(s) = section(&format!("{base}-beta.{n}")) else { continue };
            all.push(NoteRow { kind: "h".into(), title: format!("Beta {n}").into(), text: Default::default() });
            all.extend(rows(&s));
        }
    }
    all
}

/// "0.7.0-beta.1" as ("v0.7.0", "Beta 1").
fn names(version: &str) -> (String, String) {
    match version.split_once("-beta.") {
        Some((v, n)) => (format!("v{v}"), format!("Beta {n}")),
        None => (format!("v{version}"), String::new()),
    }
}

fn seen(app: &App) {
    super::save_prefs(app, |p| {
        p.insert("whats-new".into(), current_version().into());
    });
}

/// Runs this once it's been closed, or straight away when it isn't showing.
pub fn then(ui: &AppWindow, f: impl FnOnce(&AppWindow) + 'static) {
    let now = WAITING.with(|w| match w.borrow_mut().as_mut() {
        Some(list) => {
            list.push(Box::new(f));
            None
        }
        None => Some(f),
    });
    if let Some(f) = now {
        f(ui);
    }
}

/// `new_player`: gets the setup, so this version's news isn't news.
pub fn init(app: &Arc<App>, ui: &AppWindow, new_player: bool) {
    let version = current_version();
    let rows = notes(&version);
    let none = rows.is_empty();
    let g = WhatsNew::get(ui);
    let (name, edition) = names(&version);
    g.set_has_art(name == "v0.7.0");
    g.set_version(name.into());
    g.set_edition(edition.into());
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    let weak = ui.as_weak();
    g.on_show(move || {
        if let Some(ui) = weak.upgrade() {
            WhatsNew::get(&ui).set_open(true);
        }
    });
    let app2 = app.clone();
    g.on_done(move || {
        let app = &app2;
        seen(app);
        let Some(ui) = app.weak.upgrade() else { return };
        WhatsNew::get(&ui).set_open(false);
        for f in WAITING.with(|w| w.borrow_mut().take()).unwrap_or_default() {
            f(&ui);
        }
    });
    if super::prefs(app).get("whats-new").and_then(|v| v.as_str()) == Some(version.as_str()) {
        return;
    }
    if new_player || none {
        return seen(app);
    }
    WAITING.with(|w| *w.borrow_mut() = Some(Vec::new()));
    crate::intro::then(ui, |ui| {
        log::info!("what's new: showing");
        WhatsNew::get(ui).set_open(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_version_has_notes() {
        assert!(section(env!("CARGO_PKG_VERSION")).is_some(), "CHANGELOG.md has no section for this version");
        let rows = notes(env!("CARGO_PKG_VERSION"));
        assert_eq!(rows[0].kind, "lead");
        assert!(rows.iter().filter(|r| r.kind == "item" && !r.title.is_empty() && !r.text.is_empty()).count() > 5);
        assert!(rows.iter().all(|r| !r.title.contains("**") && !r.text.contains("**") && !r.text.contains('\n')));
    }

    #[test]
    fn reads_the_notes() {
        let r = rows("\n**Big one.**\n\n### Fixes\n- **Faster.** It is\n  quicker.\n- **News** has a tab.\n\nBye\nnow.\n");
        let got: Vec<_> = r.iter().map(|r| (r.kind.as_str(), r.title.as_str(), r.text.as_str())).collect();
        assert_eq!(got, [("lead", "", "Big one."), ("h", "Fixes", ""), ("item", "Faster", "It is quicker."), ("item", "", "News has a tab."), ("p", "", "Bye now.")]);
        assert!(section("0.0.0").is_none());
    }

    #[test]
    fn earlier_betas_follow() {
        let r = notes("0.7.0-beta.2");
        let at = r.iter().position(|r| r.kind == "h" && r.title == "Beta 1").expect("beta 1's notes");
        assert!(at > 0 && r[at + 1..].iter().any(|r| r.title == "Play page"));
        assert!(!notes("0.7.0-beta.1").iter().any(|r| r.title.starts_with("Beta ")));
    }

    #[test]
    fn beta_names() {
        assert_eq!(names("0.7.0-beta.1"), ("v0.7.0".into(), "Beta 1".into()));
        assert_eq!(names("0.7.0"), ("v0.7.0".into(), String::new()));
    }
}
