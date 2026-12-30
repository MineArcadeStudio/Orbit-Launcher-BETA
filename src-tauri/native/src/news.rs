//! News: Orbit's announcements and release notes (the public GitHub releases the web launcher reads),
//! the updates Settings shows (`updates`) and first-run onboarding.
//! What's been seen, the cached feed and the onboarding flag live in `<data>/native-news.json`.

mod feed;
pub mod onboarding;
pub mod updates;
pub mod whats_new;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::{ComponentHandle, Global, ModelRc, SharedString, StyledText, VecModel};

use crate::ctx::{self, App};
use crate::{AppWindow, News, NewsBlock, NewsEntry, Shell};
use feed::Entry;

/// Fetched less often than this, the saved copy is used.
const CACHE_SECS: i64 = 15 * 60;

thread_local! {
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static MODEL: Rc<VecModel<NewsEntry>> = Rc::new(VecModel::default());
    static FETCHED_AT: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
    static LOADING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What counted as seen when the page was last opened (the "New" marks stay for that visit).
    static SEEN_BEFORE: RefCell<Option<chrono::DateTime<chrono::Utc>>> = const { RefCell::new(None) };
    /// The link of the post that's open.
    static OPEN: RefCell<String> = const { RefCell::new(String::new()) };
}

// ---------- native-news.json ----------

fn prefs_path(app: &App) -> std::path::PathBuf {
    app.state.paths.root.join("native-news.json")
}

pub(crate) fn prefs(app: &App) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read_to_string(prefs_path(app))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub(crate) fn save_prefs(app: &App, change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) {
    let mut p = prefs(app);
    change(&mut p);
    let path = prefs_path(app);
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::Value::Object(p).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn seen(app: &App) -> Option<chrono::DateTime<chrono::Utc>> {
    prefs(app)
        .get("seen")
        .and_then(|v| v.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&chrono::Utc))
}

// ---------- the posts ----------

fn styled(text: &str) -> StyledText {
    StyledText::from_markdown(text).unwrap_or_else(|_| StyledText::from_plain_text(&feed::plain(text)))
}

fn date_label(e: &Entry) -> String {
    e.time().map(|t| t.with_timezone(&chrono::Local).format("%B %-d, %Y").to_string()).unwrap_or_default()
}

fn card(e: &Entry, new: bool) -> NewsEntry {
    let blocks = feed::blocks(&e.body);
    let summary: String = blocks.iter().find(|(kind, _)| *kind == "text").map(|(_, t)| feed::plain(t)).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    let summary: String = if summary.chars().count() > 180 { summary.chars().take(180).collect::<String>() + "…" } else { summary };
    NewsEntry {
        title: e.title.as_str().into(),
        date: date_label(e).into(),
        kind: e.kind.as_str().into(),
        url: e.url.as_str().into(),
        summary: summary.into(),
        new,
    }
}

/// Show `entries`, marking those newer than `seen` as new.
fn show(ui: &AppWindow, entries: Vec<Entry>, seen: Option<chrono::DateTime<chrono::Utc>>) {
    let cards: Vec<NewsEntry> = entries.iter().map(|e| card(e, seen.is_some_and(|s| e.time().is_some_and(|t| t > s)))).collect();
    MODEL.with(|m| m.set_vec(cards));
    let kinds = ["All"].into_iter().chain(feed::KINDS.into_iter().filter(|k| entries.iter().any(|e| e.kind == *k)));
    let news = News::get(ui);
    news.set_kinds(ModelRc::new(VecModel::from(kinds.map(SharedString::from).collect::<Vec<_>>())));
    ENTRIES.with(|en| *en.borrow_mut() = entries);
    pick_kind(ui, 0);
}

/// The list shows one kind of posts, or all. The open one stays open if it's among them.
fn pick_kind(ui: &AppWindow, kind: i32) {
    let news = News::get(ui);
    news.set_kind(kind);
    let wanted = slint::Model::row_data(&news.get_kinds(), kind.max(0) as usize).filter(|_| kind > 0);
    let list: Vec<NewsEntry> = MODEL.with(|m| slint::Model::iter(m.as_ref()).filter(|e| wanted.as_ref().is_none_or(|w| e.kind == *w)).collect());
    let open = OPEN.with(|o| o.borrow().clone());
    let first = if list.iter().any(|e| e.url == open) { open } else { list.first().map(|e| e.url.to_string()).unwrap_or_default() };
    news.set_shown(ModelRc::new(VecModel::from(list)));
    read(ui, &first);
}

/// A list is one block with a line per item: here each gets its own, "li". Numbered ones stay together.
fn items((kind, text): feed::Block) -> Vec<feed::Block> {
    if kind != "text" || !text.lines().all(|l| l.starts_with("- ")) {
        return vec![(kind, text)];
    }
    text.lines().map(|l| ("li", l[2..].to_string())).collect()
}

fn read(ui: &AppWindow, url: &str) {
    let news = News::get(ui);
    let Some(entry) = MODEL.with(|m| slint::Model::iter(m.as_ref()).find(|e| e.url == url)) else { return };
    let Some(body) = ENTRIES.with(|en| en.borrow().iter().find(|e| e.url == url).map(|e| e.body.clone())) else { return };
    let same = news.get_open_url_now() == url && news.get_open() == entry;
    OPEN.with(|o| *o.borrow_mut() = url.to_string());
    if same {
        return;
    }
    let blocks: Vec<NewsBlock> = feed::blocks(&body)
        .into_iter()
        .flat_map(items)
        .map(|(kind, text)| NewsBlock { kind: kind.into(), styled: if kind == "text" || kind == "li" { styled(&text) } else { StyledText::default() }, text: text.into() })
        .collect();
    news.set_open(entry);
    news.set_open_url_now(url.into());
    news.set_open_blocks(ModelRc::new(VecModel::from(blocks)));
    news.set_flip(!news.get_flip());
}

/// The News tab's dot: posts newer than what was seen.
pub(crate) fn refresh_dot(ui: &AppWindow) {
    let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
    let seen = seen(&app);
    let unseen = ENTRIES.with(|en| en.borrow().iter().filter(|e| e.time().is_some_and(|t| seen.is_none_or(|s| t > s))).count()) as i32;
    Shell::get(ui).set_news_unread(if crate::Nav::get(ui).get_page() == "news" { 0 } else { unseen });
}

thread_local! {
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
}

/// Fetch the feeds (unless the saved copy is fresh and `force` is off).
fn load(app: &Arc<App>, force: bool) {
    let now = chrono::Utc::now().timestamp();
    if !force && now - FETCHED_AT.with(|f| f.get()) < CACHE_SECS {
        return;
    }
    if LOADING.with(|l| l.replace(true)) {
        return;
    }
    if let Some(ui) = app.weak.upgrade() {
        News::get(&ui).set_refreshing(true);
    }
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { feed::fetch(&app2.state.http).await }, move |ui, result| {
        LOADING.with(|l| l.set(false));
        let news = News::get(ui);
        news.set_refreshing(false);
        match result {
            Ok(entries) => {
                FETCHED_AT.with(|f| f.set(now));
                save_prefs(&app3, |p| {
                    p.insert("cache".into(), serde_json::json!({ "fetched_at": now, "entries": entries.iter().map(Entry::to_json).collect::<Vec<_>>() }));
                });
                news.set_offline(false);
                news.set_state("ready".into());
                let on_page = crate::Nav::get(ui).get_page() == "news";
                let seen_for_marks = if on_page { SEEN_BEFORE.with(|s| *s.borrow()) } else { seen(&app3) };
                let changed = ENTRIES.with(|en| *en.borrow() != entries);
                if changed {
                    show(ui, entries, seen_for_marks);
                }
                if on_page {
                    mark_seen(&app3);
                }
            }
            Err(e) => {
                let have = ENTRIES.with(|en| !en.borrow().is_empty());
                if have {
                    news.set_offline(true);
                    news.set_state("ready".into());
                } else {
                    news.set_state("error".into());
                    news.set_error(e.clone().into());
                }
                if force {
                    ctx::toast(ui, "error", "News couldn't refresh", &e);
                }
            }
        }
        refresh_dot(ui);
    });
}

/// Everything shown counts as seen.
fn mark_seen(app: &App) {
    let newest = ENTRIES.with(|en| en.borrow().iter().filter_map(|e| e.time()).max());
    if let Some(newest) = newest {
        if seen(app).is_none_or(|s| newest > s) {
            save_prefs(app, |p| {
                p.insert("seen".into(), newest.to_rfc3339().into());
            });
        }
    }
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    let news = News::get(ui);
    MODEL.with(|m| news.set_entries(ModelRc::from(m.clone())));

    // The saved copy first, so the page and the dot are there at once.
    let p = prefs(app);
    if let Some(cache) = p.get("cache") {
        let entries: Vec<Entry> = cache.get("entries").and_then(|e| e.as_array()).map(|a| a.iter().filter_map(Entry::from_json).collect()).unwrap_or_default();
        let fetched = cache.get("fetched_at").and_then(|f| f.as_i64()).unwrap_or(0);
        if fetched <= chrono::Utc::now().timestamp() {
            FETCHED_AT.with(|f| f.set(fetched));
            show(ui, feed::validate(entries), seen(app));
            news.set_state("ready".into());
        }
    }
    refresh_dot(ui);

    {
        let app = app.clone();
        news.on_refresh(move || load(&app, true));
    }
    {
        let weak = ui.as_weak();
        news.on_pick_kind(move |i| {
            if let Some(ui) = weak.upgrade() {
                pick_kind(&ui, i);
            }
        });
        let weak = ui.as_weak();
        news.on_read(move |url| {
            if let Some(ui) = weak.upgrade() {
                read(&ui, &url);
            }
        });
    }
    {
        let weak = ui.as_weak();
        news.on_open_url(move |url| {
            if let Err(e) = orbit_launcher_lib::commands::updater::native_open_url(&url) {
                if let Some(ui) = weak.upgrade() {
                    ctx::toast(&ui, "error", "The link didn't open", &ctx::err(e));
                }
            }
        });
    }

    // Opening News: what's there counts as seen, and the dot goes.
    {
        let app = app.clone();
        ctx::on_page(move |ui, page| {
            if page != "news" {
                return;
            }
            let before = seen(&app);
            SEEN_BEFORE.with(|s| *s.borrow_mut() = before);
            let entries = ENTRIES.with(|en| en.borrow().clone());
            show(ui, entries, before);
            mark_seen(&app);
            Shell::get(ui).set_news_unread(0);
            load(&app, false);
        });
    }

    // The feed in the background after startup, for the dot.
    {
        let app = app.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(2), move || load(&app, false));
    }

    updates::init(app, ui);
    onboarding::init(app, ui);
}
