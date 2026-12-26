//! Discover: search Modrinth, a project's own page, installing content into an instance,
//! modpacks as new instances, and content updates for an instance.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use orbit_launcher_lib::api::modrinth::{Project, SearchFilters, SearchHit, Tag, Version};
use orbit_launcher_lib::commands::modrinth::{self as mr, UpdateInfo};
use orbit_launcher_lib::commands::{instance as inst, system};
use slint::{ComponentHandle, Global, Image, Model, ModelRc, SharedString, VecModel};

use crate::ctx::{self, ago, count_label, loader_label, App, Pixels};
use crate::{lobby, AppWindow, Choice, Discover, Hit, MdBlock, Nav, UpdRow, VerRow};

/// Projects on one page of results. Only the page on screen is loaded.
const PAGE: u32 = 20;
/// Project types by section (5 is Updates).
const TYPES: [&str; 5] = ["mod", "modpack", "shader", "resourcepack", "datapack"];
const SORTS: [&str; 5] = ["relevance", "downloads", "follows", "newest", "updated"];
/// Loader filter options after "Any loader".
const LOADERS: [&str; 4] = ["fabric", "quilt", "forge", "neoforge"];
const UPDATES: i32 = 5;

/// An instance things can install into.
#[derive(Clone)]
struct Target {
    id: String,
    name: String,
    game_version: String,
    /// Raw loader key: vanilla, fabric, forge, neoforge, quilt.
    loader: String,
}

#[derive(Default)]
struct St {
    started: bool,
    gen: u64,
    raw: Vec<SearchHit>,
    /// The page asked for, counted from 0.
    page: u32,
    game_versions: Vec<String>,
    category_tags: Vec<Tag>,
    cats_shown: Vec<String>,
    cats_on: Vec<String>,
    targets: Vec<Target>,
    last_lobby: Option<String>,
    installed: HashSet<String>,
    installed_versions: HashSet<String>,
    busy: HashSet<String>,
    busy_versions: HashSet<String>,
    p_gen: u64,
    project: Option<Project>,
    versions: Vec<Version>,
    gallery: usize,
    pack: Option<(String, String)>,
    pack_versions: Vec<Version>,
    updates: Vec<UpdateInfo>,
    u_gen: u64,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static HITS: Rc<VecModel<Hit>> = Rc::new(VecModel::default());
    static VERS: Rc<VecModel<VerRow>> = Rc::new(VecModel::default());
    static UPDS: Rc<VecModel<UpdRow>> = Rc::new(VecModel::default());
    static ICONS: RefCell<HashMap<String, Pixels>> = RefCell::new(HashMap::new());
    static TIMER: slint::Timer = slint::Timer::default();
}

fn hits() -> Rc<VecModel<Hit>> {
    HITS.with(|h| h.clone())
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn strings(list: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// An image from the cache, or fetched, shrunk to `size` px off the UI thread and cached.
fn with_icon(app: &Arc<App>, url: &str, size: u32, done: impl FnOnce(&AppWindow, Image) + 'static) {
    let key = format!("{size}:{url}");
    if let Some(px) = ICONS.with(|c| c.borrow().get(&key).cloned()) {
        if let Some(ui) = app.weak.upgrade() {
            done(&ui, Image::from_rgba8(px));
        }
        return;
    }
    let http = app.state.http.clone();
    let url = url.to_string();
    app.spawn(async move { ctx::fetch_thumb(&http, &url, size).await }, move |ui, px| {
        if let Some(px) = px {
            ICONS.with(|c| c.borrow_mut().insert(key, px.clone()));
            done(ui, Image::from_rgba8(px));
        }
    });
}

fn category_label(slug: &str) -> String {
    let text = slug.replace(['-', '_'], " ");
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn type_label(kind: &str) -> &'static str {
    match kind {
        "modpack" => "Modpack",
        "shader" => "Shader",
        "resourcepack" => "Resource pack",
        "datapack" => "Data pack",
        _ => "Mod",
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// "1.21.4, 1.21.3 +5" (newest first).
fn game_summary(list: &[String], shown: usize) -> String {
    if list.is_empty() {
        return "any version".into();
    }
    let recent: Vec<&String> = list.iter().rev().collect();
    if recent.len() > shown {
        format!("{} +{}", recent[..shown].iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "), recent.len() - shown)
    } else {
        recent.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
    }
}

// ---------------------------------------------------------------------------
// Compatibility (the same rules as the web launcher's install dialog)

fn loader_agnostic(kind: &str) -> bool {
    matches!(kind, "resourcepack" | "shader")
}

fn game_fits(v: &Version, gv: &str) -> bool {
    v.game_versions.is_empty() || v.game_versions.iter().any(|g| g == gv)
}

fn loader_fits(v: &Version, loader: &str, kind: &str) -> bool {
    if loader_agnostic(kind) || v.loaders.is_empty() {
        return true;
    }
    let ls: Vec<String> = v.loaders.iter().map(|l| l.to_lowercase()).collect();
    if kind == "datapack" && ls.iter().any(|l| l == "datapack") {
        return true;
    }
    ls.iter().any(|l| l == loader) || (loader == "quilt" && ls.iter().any(|l| l == "fabric"))
}

fn fits(v: &Version, t: &Target, kind: &str) -> bool {
    if kind == "mod" && t.loader == "vanilla" {
        return false;
    }
    if loader_agnostic(kind) {
        return true;
    }
    game_fits(v, &t.game_version) && loader_fits(v, &t.loader, kind)
}

/// The version to install into `t`: the newest release that fits, else the newest that fits.
/// Packs (not tied to a loader) prefer ones listing the instance's version, then any.
fn pick_version(vs: &[Version], t: &Target, kind: &str) -> Result<String, String> {
    if kind == "mod" && t.loader == "vanilla" {
        return Err("Vanilla instances can't load mods. Pick an instance with Fabric, Forge, NeoForge or Quilt.".into());
    }
    if vs.is_empty() {
        return Err("This project has no downloadable files yet.".into());
    }
    let list: Vec<&Version> = if loader_agnostic(kind) {
        let matching: Vec<&Version> = vs.iter().filter(|v| game_fits(v, &t.game_version)).collect();
        if matching.is_empty() { vs.iter().collect() } else { matching }
    } else {
        vs.iter().filter(|v| fits(v, t, kind)).collect()
    };
    if let Some(v) = list.iter().find(|v| v.version_type == "release").or(list.first()) {
        return Ok(v.id.clone());
    }
    let any_game = vs.iter().any(|v| game_fits(v, &t.game_version));
    Err(if any_game {
        format!("Not available for {}.", loader_label(&t.loader))
    } else {
        format!("Not available for Minecraft {}.", t.game_version)
    })
}

// ---------------------------------------------------------------------------
// Markdown, simply: headings, paragraphs, lists, quotes, code. Links become their text.

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&amp;", "&")
}

/// HTML in a description turned into markdown-ish lines; other tags dropped.
fn strip_html(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let is_tag = after.chars().next().map(|c| c.is_ascii_alphabetic() || c == '/' || c == '!').unwrap_or(false);
        let Some(end) = after.find('>').filter(|_| is_tag) else {
            out.push('<');
            rest = after;
            continue;
        };
        let tag = after[..end].trim().to_ascii_lowercase();
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        let closing = tag.starts_with('/');
        match (name.as_str(), closing) {
            ("br", _) => out.push('\n'),
            ("p" | "div" | "center" | "ul" | "ol" | "table" | "tr" | "blockquote" | "details" | "summary", _) => out.push_str("\n\n"),
            ("h1", false) => out.push_str("\n\n# "),
            ("h2", false) => out.push_str("\n\n## "),
            ("h3" | "h4" | "h5" | "h6", false) => out.push_str("\n\n### "),
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => out.push_str("\n\n"),
            ("li", false) => out.push_str("\n- "),
            ("hr", _) => out.push_str("\n\n---\n\n"),
            ("td" | "th", true) => out.push_str("  "),
            _ => {}
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    decode_entities(&out)
}

/// Inline markdown to plain text: images dropped, links to their text, emphasis marks removed.
/// The index of the bracket closing the one at `open`, counting nested pairs.
fn matching(chars: &[char], open: usize, (l, r): (char, char)) -> Option<usize> {
    let mut depth = 0;
    for (j, &c) in chars.iter().enumerate().skip(open) {
        if c == l {
            depth += 1;
        } else if c == r {
            depth -= 1;
            if depth == 0 {
                return Some(j);
            }
        }
    }
    None
}

fn inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // ![alt](url) and [text](url), nested too: badges are links around images.
        if (c == '!' && chars.get(i + 1) == Some(&'[')) || c == '[' {
            let image = c == '!';
            let open = if image { i + 1 } else { i };
            if let Some(close) = matching(&chars, open, ('[', ']')) {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = matching(&chars, close + 1, ('(', ')')) {
                        if !image {
                            out.push_str(&inline(&chars[open + 1..close].iter().collect::<String>()));
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        let prev_word = i > 0 && chars[i - 1].is_alphanumeric();
        let next_word = chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
        if c == '`' || c == '*' || (c == '~' && chars.get(i + 1) == Some(&'~')) || (c == '_' && !(prev_word && next_word)) {
            i += if c == '~' { 2 } else { 1 };
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn md_blocks(src: &str) -> Vec<MdBlock> {
    let text = strip_html(src);
    let mut blocks: Vec<MdBlock> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut code: Option<Vec<String>> = None;
    let push = |blocks: &mut Vec<MdBlock>, kind: &str, text: String| {
        if !text.trim().is_empty() || kind == "rule" {
            blocks.push(MdBlock { kind: kind.into(), text: text.into() });
        }
    };
    let flush = |blocks: &mut Vec<MdBlock>, para: &mut Vec<String>| {
        if !para.is_empty() {
            let joined = inline(&para.join(" "));
            push(blocks, "p", joined);
            para.clear();
        }
    };
    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            match code.take() {
                Some(lines) => push(&mut blocks, "code", lines.join("\n")),
                None => {
                    flush(&mut blocks, &mut para);
                    code = Some(Vec::new());
                }
            }
            continue;
        }
        if let Some(lines) = code.as_mut() {
            lines.push(line.to_string());
            continue;
        }
        if t.is_empty() {
            flush(&mut blocks, &mut para);
            continue;
        }
        if let Some(h) = t.strip_prefix("### ").or_else(|| t.strip_prefix("#### ")).or_else(|| t.strip_prefix("##### ")) {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "h3", inline(h.trim_matches('#')));
        } else if let Some(h) = t.strip_prefix("## ") {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "h2", inline(h.trim_matches('#')));
        } else if let Some(h) = t.strip_prefix("# ") {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "h1", inline(h.trim_matches('#')));
        } else if t.len() >= 3 && (t.chars().all(|c| c == '-' || c == ' ') || t.chars().all(|c| c == '*' || c == ' ') || t.chars().all(|c| c == '_' || c == ' ')) {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "rule", String::new());
        } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "li", inline(item));
        } else if t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.split_once(". ").is_some_and(|(n, _)| n.chars().all(|c| c.is_ascii_digit())) {
            flush(&mut blocks, &mut para);
            let (n, item) = t.split_once(". ").unwrap_or(("", t));
            push(&mut blocks, "li", format!("{n}. {}", inline(item)));
        } else if let Some(q) = t.strip_prefix('>') {
            flush(&mut blocks, &mut para);
            push(&mut blocks, "quote", inline(q));
        } else if t.starts_with('|') {
            flush(&mut blocks, &mut para);
            if !t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
                let cells: Vec<String> = t.trim_matches('|').split('|').map(|c| inline(c)).filter(|c| !c.is_empty()).collect();
                push(&mut blocks, "p", cells.join("   ·   "));
            }
        } else {
            para.push(t.to_string());
        }
        if blocks.len() > 600 {
            break;
        }
    }
    if let Some(lines) = code {
        push(&mut blocks, "code", lines.join("\n"));
    }
    flush(&mut blocks, &mut para);
    blocks
}

// ---------------------------------------------------------------------------
// Targets: which instance things install into

fn target(ui: &AppWindow) -> Option<Target> {
    let i = Discover::get(ui).get_target();
    st(|s| s.targets.get(i.max(0) as usize).cloned())
}

/// Re-read instances. Follows the Play page's selection when it changed since the last visit.
/// `prefer` is an instance the player chose to add content to from its instance page; it wins over
/// the current pick and the lobby selection.
fn refresh_targets(app: &Arc<App>, ui: &AppWindow, prefer: Option<String>) {
    let mut list = app.block(inst::instance_list_with(&app.state));
    list.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(a.name.cmp(&b.name)));
    let targets: Vec<Target> = list
        .iter()
        .map(|i| Target { id: i.id.clone(), name: i.name.clone(), game_version: i.game_version.clone(), loader: if i.loader.is_empty() { "vanilla".into() } else { i.loader.to_lowercase() } })
        .collect();
    let lobby_id = lobby::selected().map(|r| r.id);
    let d = Discover::get(ui);
    let current = target(ui).map(|t| t.id);
    let follow = st(|s| s.last_lobby != lobby_id);
    let want = if follow || current.is_none() { lobby_id.clone() } else { current.clone() };
    let want = prefer.filter(|id| targets.iter().any(|t| &t.id == id)).or(want);
    let index = want.and_then(|id| targets.iter().position(|t| t.id == id)).unwrap_or(0);
    d.set_targets(strings(targets.iter().map(|t| format!("{} · {} {}", t.name, loader_label(&t.loader), t.game_version))));
    let changed = targets.get(index).map(|t| t.id.clone()) != current;
    st(|s| {
        s.targets = targets;
        s.last_lobby = lobby_id;
    });
    d.set_target(index as i32);
    if changed {
        target_changed(app, ui, false);
    }
    update_note(ui);
}

fn update_note(ui: &AppWindow) {
    let d = Discover::get(ui);
    let note = match target(ui) {
        Some(t) if d.get_section() == 0 && t.loader == "vanilla" => "Vanilla can't load mods",
        _ => "",
    };
    d.set_target_note(note.into());
}

/// The target instance changed: its installed projects, the filters it suggests, then results.
fn target_changed(app: &Arc<App>, ui: &AppWindow, search: bool) {
    update_note(ui);
    load_installed(app, ui);
    let section = Discover::get(ui).get_section();
    if section == UPDATES {
        load_updates(app, ui);
        return;
    }
    apply_target_filters(ui);
    if search {
        run_search(app, ui, 0);
    }
}

fn load_installed(app: &Arc<App>, ui: &AppWindow) {
    let Some(t) = target(ui) else {
        st(|s| {
            s.installed.clear();
            s.installed_versions.clear();
        });
        refresh_states(ui);
        return;
    };
    let app2 = app.clone();
    let id = t.id.clone();
    app.spawn(async move { inst::instance_get_with(&app2.state, id).await.ok() }, move |ui, found| {
        if target(ui).map(|x| x.id) != Some(t.id) {
            return;
        }
        st(|s| {
            s.installed = found.iter().flat_map(|i| i.installed_projects.iter().map(|p| p.project_id.clone())).collect();
            s.installed_versions = found.iter().flat_map(|i| i.installed_projects.iter().map(|p| p.version_id.clone())).collect();
        });
        refresh_states(ui);
    });
}

/// Game version and loader filters suggested by the target (modpacks: any).
fn apply_target_filters(ui: &AppWindow) {
    let d = Discover::get(ui);
    let section = d.get_section();
    let t = target(ui);
    if section == 1 || t.is_none() {
        d.set_game_version(0);
        d.set_loader(0);
        return;
    }
    let t = t.unwrap();
    let gv_index = st(|s| {
        if !s.game_versions.contains(&t.game_version) && !t.game_version.is_empty() {
            s.game_versions.insert(0, t.game_version.clone());
        }
        s.game_versions.iter().position(|g| *g == t.game_version)
    });
    set_game_versions(ui);
    d.set_game_version(gv_index.map(|i| i as i32 + 1).unwrap_or(0));
    let loader = if section == 0 { LOADERS.iter().position(|l| *l == t.loader).map(|i| i as i32 + 1).unwrap_or(0) } else { 0 };
    d.set_loader(loader);
}

fn set_game_versions(ui: &AppWindow) {
    let list = st(|s| s.game_versions.clone());
    Discover::get(ui).set_game_versions(strings(std::iter::once("Any version".to_string()).chain(list)));
}

// ---------------------------------------------------------------------------
// Search

fn hit_row(h: &SearchHit) -> Hit {
    let tags: Vec<String> = h.display_categories.iter().filter(|c| !LOADERS.contains(&c.as_str())).take(3).map(|c| category_label(c)).collect();
    Hit {
        id: h.project_id.clone().into(),
        title: h.title.clone().into(),
        author: h.author.clone().into(),
        description: h.description.clone().into(),
        downloads: count_label(h.downloads).into(),
        updated: h.date_modified.as_deref().map(|d| ago(d).trim_end_matches(" ago").replace(" months", " mo")).unwrap_or_default().into(),
        tags: tags.join(" · ").into(),
        icon: Image::default(),
        has_icon: false,
        state: "".into(),
    }
}

fn state_for(s: &St, id: &str, pack: bool) -> &'static str {
    if s.busy.contains(id) {
        "busy"
    } else if !pack && s.installed.contains(id) {
        "installed"
    } else {
        ""
    }
}

/// Install buttons: busy / installed / install, everywhere they show.
fn refresh_states(ui: &AppWindow) {
    let d = Discover::get(ui);
    let pack = d.get_section() == 1;
    let model = hits();
    ST.with(|s| {
        let s = s.borrow();
        for i in 0..model.row_count() {
            if let Some(mut row) = model.row_data(i) {
                let state = state_for(&s, &row.id, pack);
                if row.state != state {
                    row.state = state.into();
                    model.set_row_data(i, row);
                }
            }
        }
        if let Some(p) = &s.project {
            let mut head = d.get_project();
            head.state = state_for(&s, &p.id, p.project_type == "modpack").into();
            d.set_project(head);
        }
        VERS.with(|vers| {
            for i in 0..vers.row_count() {
                if let Some(mut row) = vers.row_data(i) {
                    let state = if s.busy_versions.contains(row.id.as_str()) {
                        "busy"
                    } else if s.installed_versions.contains(row.id.as_str()) {
                        "installed"
                    } else {
                        ""
                    };
                    if row.state != state {
                        row.state = state.into();
                        vers.set_row_data(i, row);
                    }
                }
            }
        });
    });
}

fn filters(ui: &AppWindow) -> SearchFilters {
    let d = Discover::get(ui);
    let section = d.get_section().clamp(0, 4) as usize;
    let kind = TYPES[section];
    let gv = d.get_game_version();
    let loader = d.get_loader();
    let applies = matches!(kind, "mod" | "modpack" | "datapack");
    st(|s| SearchFilters {
        query: d.get_query().trim().to_string(),
        project_type: Some(kind.into()),
        game_version: if gv > 0 { s.game_versions.get(gv as usize - 1).cloned() } else { None },
        loader: if applies && loader > 0 { Some(LOADERS[loader as usize - 1].into()) } else { None },
        categories: s.cats_on.clone(),
        index: Some(SORTS[d.get_sort().clamp(0, 4) as usize].into()),
    })
}

/// The page buttons to show around `page` (from 1): at most seven, 0 for a gap.
fn page_buttons(page: u32, pages: u32) -> Vec<i32> {
    if pages <= 7 {
        return (1..=pages as i32).collect();
    }
    let (p, last) = (page as i32, pages as i32);
    if p <= 4 {
        vec![1, 2, 3, 4, 5, 0, last]
    } else if p >= last - 3 {
        vec![1, 0, last - 4, last - 3, last - 2, last - 1, last]
    } else {
        vec![1, 0, p - 1, p, p + 1, 0, last]
    }
}

fn run_search(app: &Arc<App>, ui: &AppWindow, page: u32) {
    let d = Discover::get(ui);
    if d.get_section() == UPDATES {
        return;
    }
    let f = filters(ui);
    d.set_filtered(f.game_version.is_some() || f.loader.is_some() || !f.categories.is_empty());
    let gen = st(|s| {
        s.gen += 1;
        s.page = page;
        s.gen
    });
    let offset = page * PAGE;
    d.set_page_loading(true);
    if hits().row_count() == 0 {
        d.set_state("loading".into());
    } else {
        d.set_results_line(if page > 0 { format!("Loading page {}…", page + 1) } else { "Searching…".into() }.into());
    }
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { mr::modrinth_search_with(&app2.state, f, None, Some(PAGE), Some(offset)).await }, move |ui, result| {
        if st(|s| s.gen) != gen {
            return;
        }
        let d = Discover::get(ui);
        d.set_page_loading(false);
        match result {
            Ok(resp) => {
                let model = hits();
                model.set_vec(Vec::new());
                d.set_scroll_reset(d.get_scroll_reset() + 1);
                let pack = d.get_section() == 1;
                let new: Vec<SearchHit> = resp.hits;
                ST.with(|s| {
                    let s = s.borrow();
                    for h in &new {
                        let mut row = hit_row(h);
                        row.state = state_for(&s, &h.project_id, pack).into();
                        model.push(row);
                    }
                });
                let total = resp.total_hits;
                let count = new.len();
                st(|s| s.raw = new.clone());
                let pages = total.div_ceil(PAGE).max(1);
                d.set_page(page as i32 + 1);
                d.set_pages(pages as i32);
                d.set_page_list(ModelRc::new(VecModel::from(page_buttons(page + 1, pages))));
                let mut line = format!("{} {}", group_digits(total as u64), if total == 1 { "project" } else { "projects" });
                if pages > 1 {
                    line += &format!(" · page {} of {}", group_digits(page as u64 + 1), group_digits(pages as u64));
                }
                d.set_results_line(line.into());
                d.set_state(if count == 0 { "empty" } else { "ok" }.into());
                for h in new {
                    let Some(url) = h.icon_url.filter(|u| !u.is_empty()) else { continue };
                    let id = h.project_id.clone();
                    with_icon(&app3, &url, 96, move |_, img| {
                        let model = hits();
                        if let Some(i) = (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|r| r.id == id.as_str())) {
                            let mut row = model.row_data(i).unwrap();
                            row.icon = img;
                            row.has_icon = true;
                            model.set_row_data(i, row);
                        }
                    });
                }
            }
            Err(e) => {
                d.set_error(ctx::err(&e).into());
                d.set_state("error".into());
                hits().set_vec(Vec::new());
                st(|s| s.raw.clear());
            }
        }
    });
}

fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn set_categories(ui: &AppWindow) {
    let d = Discover::get(ui);
    let section = d.get_section().clamp(0, 4) as usize;
    let kind = if TYPES[section] == "datapack" { "mod" } else { TYPES[section] };
    let (shown, on) = st(|s| {
        s.cats_shown = s
            .category_tags
            .iter()
            .filter(|t| t.project_type.as_deref() == Some(kind) && t.header.as_deref() != Some("resolutions") && !LOADERS.contains(&t.name.as_str()))
            .map(|t| t.name.clone())
            .collect();
        (s.cats_shown.clone(), s.cats_on.clone())
    });
    let rows: Vec<Choice> = shown.iter().map(|c| Choice { label: category_label(c).into(), on: on.contains(c) }).collect();
    d.set_categories(ModelRc::new(VecModel::from(rows)));
    d.set_category_count(on.len() as i32);
}

fn set_section(app: &Arc<App>, ui: &AppWindow, section: i32) {
    let d = Discover::get(ui);
    d.set_section(section);
    d.set_project_open(false);
    update_note(ui);
    if section == UPDATES {
        load_updates(app, ui);
        return;
    }
    let kind = TYPES[section.clamp(0, 4) as usize];
    d.set_loader_applies(matches!(kind, "mod" | "modpack" | "datapack"));
    st(|s| s.cats_on.clear());
    set_categories(ui);
    apply_target_filters(ui);
    hits().set_vec(Vec::new());
    st(|s| s.raw.clear());
    run_search(app, ui, 0);
}

// ---------------------------------------------------------------------------
// Installing

fn set_busy(ui: &AppWindow, project: &str, version: Option<&str>, on: bool) {
    st(|s| {
        if on {
            s.busy.insert(project.to_string());
            if let Some(v) = version {
                s.busy_versions.insert(v.to_string());
            }
        } else {
            s.busy.remove(project);
            if let Some(v) = version {
                s.busy_versions.remove(v);
            }
        }
    });
    refresh_states(ui);
}

/// Install a project (and what it needs) into the target instance.
fn install_content(app: &Arc<App>, ui: &AppWindow, pid: String, kind: String, title: String, version: Option<String>) {
    let Some(t) = target(ui) else {
        ctx::toast(ui, "error", "No instance to install into", "Make an instance first, from the Play page.");
        return;
    };
    if kind == "mod" && t.loader == "vanilla" {
        ctx::toast(ui, "error", "Vanilla instances can't load mods", "Pick an instance with Fabric, Forge, NeoForge or Quilt, or make a new one.");
        return;
    }
    if st(|s| s.busy.contains(&pid)) {
        return;
    }
    set_busy(ui, &pid, version.as_deref(), true);
    let app2 = app.clone();
    let t2 = t.clone();
    let (pid2, kind2, version2) = (pid.clone(), kind.clone(), version.clone());
    app.spawn(
        async move {
            let vid = match version2 {
                Some(v) => v,
                None => {
                    let vs = mr::modrinth_versions_with(&app2.state, pid2.clone(), None, None).await.map_err(ctx::err)?;
                    pick_version(&vs, &t2, &kind2)?
                }
            };
            let records = mr::modrinth_install_with(&app2.host, &app2.state, t2.id.clone(), pid2, Some(vid.clone())).await.map_err(ctx::err)?;
            Ok::<_, String>((records.len(), vid))
        },
        move |ui, result| {
            set_busy(ui, &pid, version.as_deref(), false);
            match result {
                Ok((count, vid)) => {
                    if target(ui).map(|x| x.id) == Some(t.id.clone()) {
                        st(|s| {
                            s.installed.insert(pid.clone());
                            s.installed_versions.insert(vid);
                        });
                        refresh_states(ui);
                    }
                    let extra = count.saturating_sub(1);
                    let body = if extra > 0 { format!("Into {}, with {}.", t.name, plural(extra, "dependency", "dependencies")) } else { format!("Into {}.", t.name) };
                    let id = t.id.clone();
                    ctx::toast_with(ui, "success", &format!("Installed {title}"), &body, "Open instance", Some(Rc::new(move |ui: &AppWindow| Nav::get(ui).invoke_open_instance(id.clone().into()))));
                    lobby::refresh();
                }
                Err(e) => {
                    ctx::toast(ui, "error", &format!("Couldn't install {title}"), &e);
                }
            }
        },
    );
}

fn install_hit(app: &Arc<App>, ui: &AppWindow, i: usize) {
    let Some(h) = st(|s| s.raw.get(i).cloned()) else { return };
    if h.project_type == "modpack" {
        open_pack(app, ui, h.project_id, h.title, h.icon_url, None);
    } else {
        install_content(app, ui, h.project_id, h.project_type, h.title, None);
    }
}

// ---------------------------------------------------------------------------
// The project page

fn open_project(app: &Arc<App>, ui: &AppWindow, id: String, head: Hit, icon_url: Option<String>) {
    let d = Discover::get(ui);
    let gen = st(|s| {
        s.p_gen += 1;
        s.project = None;
        s.versions.clear();
        s.gallery = 0;
        s.p_gen
    });
    d.set_project_open(true);
    d.set_p_state("loading".into());
    d.set_p_tab(0);
    d.set_p_body(ModelRc::default());
    d.set_p_has_gallery(false);
    d.set_p_deps("".into());
    d.set_p_fit("".into());
    d.set_project(head);
    VERS.with(|v| v.set_vec(Vec::new()));
    let app2 = app.clone();
    let app3 = app.clone();
    let id2 = id.clone();
    app.spawn(
        async move {
            let (p, v) = tokio::join!(mr::modrinth_project_with(&app2.state, id2.clone()), mr::modrinth_versions_with(&app2.state, id2, None, None));
            (p, v)
        },
        move |ui, (project, versions)| {
            if st(|s| s.p_gen) != gen {
                return;
            }
            let d = Discover::get(ui);
            let project = match project {
                Ok(p) => p,
                Err(e) => {
                    d.set_p_error(ctx::err(&e).into());
                    d.set_p_state("error".into());
                    return;
                }
            };
            let versions = versions.unwrap_or_default();
            let mut head = d.get_project();
            head.title = project.title.clone().into();
            head.description = project.description.clone().into();
            d.set_project(head);
            d.set_p_kind(type_label(&project.project_type).into());
            d.set_p_is_pack(project.project_type == "modpack");
            let mut stats = vec![format!("{} downloads", count_label(project.downloads))];
            if project.followers > 0 {
                stats.push(format!("{} followers", count_label(project.followers)));
            }
            if let Some(u) = project.updated.as_deref() {
                stats.push(format!("updated {}", ago(u)));
            }
            if let Some(l) = &project.license {
                let name = if l.name.is_empty() { &l.id } else { &l.name };
                if !name.is_empty() {
                    stats.push(name.clone());
                }
            }
            d.set_p_stats(stats.join(" · ").into());
            let body = if project.body.trim().is_empty() { Vec::new() } else { md_blocks(&project.body) };
            d.set_p_body(ModelRc::new(VecModel::from(body)));
            let gallery_start = project.gallery.iter().position(|g| g.featured).unwrap_or(0);
            d.set_p_has_gallery(!project.gallery.is_empty());
            d.set_p_gallery_count(project.gallery.len() as i32);
            if head_icon_missing(ui) {
                if let Some(url) = project.icon_url.clone().or(icon_url) {
                    with_icon(&app3, &url, 96, move |ui, img| {
                        if st(|s| s.p_gen) == gen {
                            let d = Discover::get(ui);
                            let mut head = d.get_project();
                            head.icon = img;
                            head.has_icon = true;
                            d.set_project(head);
                        }
                    });
                }
            }
            st(|s| {
                s.project = Some(project);
                s.versions = versions;
                s.gallery = gallery_start;
            });
            show_gallery(&app3, ui);
            fill_versions(&app3, ui);
            d.set_p_state("ok".into());
            refresh_states(ui);
        },
    );
}

fn head_icon_missing(ui: &AppWindow) -> bool {
    !Discover::get(ui).get_project().has_icon
}

/// The versions list, what fits the target, and what else installing brings along.
fn fill_versions(app: &Arc<App>, ui: &AppWindow) {
    let d = Discover::get(ui);
    let Some((project, versions)) = st(|s| s.project.clone().map(|p| (p, s.versions.clone()))) else { return };
    let kind = project.project_type.clone();
    let t = target(ui);
    let rows: Vec<VerRow> = versions
        .iter()
        .take(200)
        .map(|v| {
            let primary = v.files.iter().find(|f| f.primary).or(v.files.first());
            let mut meta = vec![
                if v.loaders.is_empty() { "Any loader".to_string() } else { v.loaders.iter().map(|l| loader_label(l)).collect::<Vec<_>>().join(", ") },
                game_summary(&v.game_versions, 3),
            ];
            if let Some(p) = v.date_published.as_deref() {
                meta.push(ago(p));
            }
            if let Some(f) = primary.filter(|f| f.size > 0) {
                meta.push(ctx::size_label(f.size));
            }
            VerRow {
                id: v.id.clone().into(),
                name: if v.version_number.is_empty() { v.name.clone() } else { v.version_number.clone() }.into(),
                meta: meta.join(" · ").into(),
                kind: if v.version_type.is_empty() { "release".into() } else { v.version_type.clone().into() },
                fits: t.as_ref().is_some_and(|t| fits(v, t, &kind)),
                state: "".into(),
            }
        })
        .collect();
    VERS.with(|m| m.set_vec(rows));
    d.set_p_versions(ModelRc::from(VERS.with(|m| m.clone())));
    let fitting = t.as_ref().map(|t| versions.iter().filter(|v| fits(v, t, &kind)).count()).unwrap_or(0);
    d.set_p_versions_line(match &t {
        Some(t) if kind != "modpack" => format!("{} of {} fit {}", fitting, versions.len(), t.name),
        _ => plural(versions.len(), "version", "versions"),
    }.into());
    d.set_p_deps("".into());
    if kind == "modpack" {
        d.set_p_fit("Installs as a new instance".into());
        d.set_p_fits(!versions.is_empty());
        return;
    }
    let Some(t) = t else {
        d.set_p_fit("Make an instance to install this into.".into());
        d.set_p_fits(false);
        return;
    };
    match pick_version(&versions, &t, &kind) {
        Ok(vid) => {
            d.set_p_fit(format!("Into {}", t.name).into());
            d.set_p_fits(true);
            let gen = st(|s| s.p_gen);
            let app2 = app.clone();
            let pid = project.id.clone();
            app.spawn(async move { mr::modrinth_dependencies_with(&app2.state, t.id.clone(), vid).await }, move |ui, deps| {
                if st(|s| s.p_gen) != gen {
                    return;
                }
                let Ok(deps) = deps else { return };
                let names: Vec<String> = st(|s| deps.iter().filter(|f| f.project_id != pid && f.dependency && !s.installed.contains(&f.project_id)).map(|f| if f.title.is_empty() { f.filename.clone() } else { f.title.clone() }).collect());
                if !names.is_empty() {
                    let list = if names.len() > 1 { format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]) } else { names[0].clone() };
                    Discover::get(ui).set_p_deps(format!("Also installs {list}").into());
                }
            });
        }
        Err(reason) => {
            d.set_p_fit(format!("{}: {}", t.name, reason.trim_end_matches('.')).into());
            d.set_p_fits(false);
        }
    }
}

fn show_gallery(app: &Arc<App>, ui: &AppWindow) {
    let d = Discover::get(ui);
    let Some((item, index, gen)) = st(|s| s.project.as_ref().and_then(|p| p.gallery.get(s.gallery).cloned()).map(|g| (g, s.gallery, s.p_gen))) else { return };
    d.set_p_gallery_index(index as i32);
    let caption = [item.title.clone().unwrap_or_default(), item.description.clone().unwrap_or_default()].into_iter().filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join(": ");
    d.set_p_gallery_caption(caption.into());
    with_icon(app, &item.url, 840, move |ui, img| {
        if st(|s| s.p_gen == gen && s.gallery == index) {
            Discover::get(ui).set_p_gallery(img);
        }
    });
}

// ---------------------------------------------------------------------------
// Modpacks: a new instance each

fn pack_label(v: &Version) -> String {
    let mut parts = vec![format!("{}{}", if v.version_number.is_empty() { &v.name } else { &v.version_number }, if v.version_type.is_empty() || v.version_type == "release" { String::new() } else { format!(" ({})", v.version_type) })];
    if !v.game_versions.is_empty() {
        parts.push(format!("Minecraft {}", game_summary(&v.game_versions, 2)));
    }
    if !v.loaders.is_empty() {
        parts.push(v.loaders.iter().map(|l| loader_label(l)).collect::<Vec<_>>().join(", "));
    }
    parts.join(" · ")
}

fn pack_info(ui: &AppWindow) {
    let d = Discover::get(ui);
    let i = d.get_pack_version().max(0) as usize;
    let info = st(|s| {
        s.pack_versions.get(i).map(|v| {
            let mut parts = Vec::new();
            if !v.game_versions.is_empty() {
                parts.push(format!("Minecraft {}", v.game_versions.iter().rev().cloned().collect::<Vec<_>>().join(", ")));
            }
            if !v.loaders.is_empty() {
                parts.push(v.loaders.iter().map(|l| loader_label(l)).collect::<Vec<_>>().join(", "));
            }
            if let Some(p) = v.date_published.as_deref() {
                parts.push(format!("published {}", ago(p)));
            }
            parts.join(" · ")
        })
    });
    d.set_pack_info(info.unwrap_or_default().into());
}

fn open_pack(app: &Arc<App>, ui: &AppWindow, id: String, title: String, icon_url: Option<String>, version: Option<String>) {
    let d = Discover::get(ui);
    d.set_pack_open(true);
    d.set_pack_title(title.clone().into());
    d.set_pack_name(title.clone().into());
    d.set_pack_state("loading".into());
    d.set_pack_error("".into());
    d.set_pack_info("".into());
    d.set_pack_busy(false);
    d.set_pack_has_icon(false);
    d.set_pack_versions(ModelRc::default());
    st(|s| {
        s.pack = Some((id.clone(), title));
        s.pack_versions.clear();
    });
    if let Some(url) = icon_url.filter(|u| !u.is_empty()) {
        let pid = id.clone();
        with_icon(app, &url, 96, move |ui, img| {
            if st(|s| s.pack.as_ref().map(|p| p.0 == pid).unwrap_or(false)) {
                let d = Discover::get(ui);
                d.set_pack_icon(img);
                d.set_pack_has_icon(true);
            }
        });
    }
    let app2 = app.clone();
    let pid = id.clone();
    app.spawn(async move { mr::modrinth_versions_with(&app2.state, pid, None, None).await }, move |ui, result| {
        if !st(|s| s.pack.as_ref().map(|p| p.0 == id).unwrap_or(false)) {
            return;
        }
        let d = Discover::get(ui);
        match result {
            Ok(vs) => {
                let index = version.and_then(|v| vs.iter().position(|x| x.id == v)).or_else(|| vs.iter().position(|v| v.version_type == "release")).unwrap_or(0);
                d.set_pack_versions(strings(vs.iter().map(pack_label)));
                d.set_pack_version(index as i32);
                if vs.is_empty() {
                    d.set_pack_error("This modpack has no published versions.".into());
                }
                st(|s| s.pack_versions = vs);
                pack_info(ui);
                d.set_pack_state("ok".into());
            }
            Err(e) => {
                d.set_pack_error(format!("Couldn't load versions. {}", ctx::err(&e)).into());
                d.set_pack_state("error".into());
            }
        }
    });
}

fn create_pack(app: &Arc<App>, ui: &AppWindow) {
    let d = Discover::get(ui);
    let Some((id, title)) = st(|s| s.pack.clone()) else { return };
    let Some(vid) = st(|s| s.pack_versions.get(d.get_pack_version().max(0) as usize).map(|v| v.id.clone())) else { return };
    let name = d.get_pack_name().trim().to_string();
    let name = if name.is_empty() { title.clone() } else { name };
    d.set_pack_busy(true);
    d.set_pack_error("".into());
    set_busy(ui, &id, None, true);
    let app2 = app.clone();
    let app3 = app.clone();
    let id2 = id.clone();
    app.spawn(async move { mr::modrinth_install_modpack_with(&app2.host, &app2.state, id2, Some(vid), Some(name)).await }, move |ui, result| {
        let d = Discover::get(ui);
        d.set_pack_busy(false);
        set_busy(ui, &id, None, false);
        match result {
            Ok(instance) => {
                d.set_pack_open(false);
                st(|s| s.pack = None);
                let skipped = instance.skipped_files.len();
                let body = if skipped > 0 { format!("{} couldn't be downloaded and were left out.", plural(skipped, "file", "files")) } else { "It's selected on the Play page.".to_string() };
                lobby::refresh();
                lobby::select_id(&app3, &instance.id);
                let iid = instance.id.clone();
                ctx::toast_with(ui, "success", &format!("Installed {}", instance.name), &body, "Open instance", Some(Rc::new(move |ui: &AppWindow| Nav::get(ui).invoke_open_instance(iid.clone().into()))));
                refresh_targets(&app3, ui, None);
            }
            Err(e) => {
                d.set_pack_error(ctx::err(&e).into());
                ctx::toast(ui, "error", &format!("Couldn't install {title}"), &ctx::err(&e));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Updates

fn upd_rows(list: &[UpdateInfo]) -> Vec<UpdRow> {
    list.iter()
        .map(|u| UpdRow {
            project_id: u.project_id.clone().into(),
            title: u.title.clone().into(),
            sub: format!("{} · new version {}", type_label(&u.project_type), u.latest_version_name).into(),
            icon: Image::default(),
            has_icon: false,
            state: "".into(),
        })
        .collect()
}

fn load_updates(app: &Arc<App>, ui: &AppWindow) {
    let d = Discover::get(ui);
    let Some(t) = target(ui) else {
        d.set_u_state("none".into());
        return;
    };
    let gen = st(|s| {
        s.u_gen += 1;
        s.u_gen
    });
    d.set_u_state("loading".into());
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { mr::modrinth_check_updates_with(&app2.state, t.id).await }, move |ui, result| {
        if st(|s| s.u_gen) != gen {
            return;
        }
        let d = Discover::get(ui);
        match result {
            Ok(list) => {
                UPDS.with(|m| m.set_vec(upd_rows(&list)));
                d.set_updates(ModelRc::from(UPDS.with(|m| m.clone())));
                d.set_u_state(if list.is_empty() { "empty" } else { "ok" }.into());
                for u in &list {
                    let Some(url) = u.icon_url.clone().filter(|u| !u.is_empty()) else { continue };
                    let pid = u.project_id.clone();
                    with_icon(&app3, &url, 96, move |_, img| {
                        UPDS.with(|m| {
                            if let Some(i) = (0..m.row_count()).find(|&i| m.row_data(i).is_some_and(|r| r.project_id == pid.as_str())) {
                                let mut row = m.row_data(i).unwrap();
                                row.icon = img;
                                row.has_icon = true;
                                m.set_row_data(i, row);
                            }
                        });
                    });
                }
                st(|s| s.updates = list);
            }
            Err(e) => {
                d.set_u_error(ctx::err(&e).into());
                d.set_u_state("error".into());
            }
        }
    });
}

fn set_upd_state(pid: &str, state: &str) {
    UPDS.with(|m| {
        if let Some(i) = (0..m.row_count()).find(|&i| m.row_data(i).is_some_and(|r| r.project_id == pid)) {
            let mut row = m.row_data(i).unwrap();
            row.state = state.into();
            m.set_row_data(i, row);
        }
    });
}

fn update_one(app: &Arc<App>, ui: &AppWindow, i: usize) {
    let Some(t) = target(ui) else { return };
    let Some(u) = st(|s| s.updates.get(i).cloned()) else { return };
    set_upd_state(&u.project_id, "busy");
    let app2 = app.clone();
    let (iid, vid) = (t.id.clone(), u.latest_version_id.clone());
    app.spawn(async move { mr::modrinth_apply_update_with(&app2.host, &app2.state, iid, vid).await }, move |ui, result| match result {
        Ok(()) => {
            set_upd_state(&u.project_id, "done");
            ctx::toast(ui, "success", &format!("Updated {}", u.title), &format!("Now on {}.", u.latest_version_name));
            lobby::refresh();
        }
        Err(e) => {
            set_upd_state(&u.project_id, "");
            ctx::toast(ui, "error", &format!("Couldn't update {}", u.title), &ctx::err(&e));
        }
    });
}

fn update_all(app: &Arc<App>, ui: &AppWindow) {
    let Some(t) = target(ui) else { return };
    let d = Discover::get(ui);
    d.set_u_all_busy(true);
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { mr::modrinth_update_all_with(&app2.host, &app2.state, t.id).await }, move |ui, result| {
        Discover::get(ui).set_u_all_busy(false);
        match result {
            Ok(n) => {
                ctx::toast(ui, "success", &format!("Updated {}", plural(n, "project", "projects")), "");
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't finish updating", &ctx::err(&e));
            }
        }
        lobby::refresh();
        load_installed(&app3, ui);
        load_updates(&app3, ui);
    });
}

// ---------------------------------------------------------------------------

fn load_tags(app: &Arc<App>) {
    let app2 = app.clone();
    app.spawn(
        async move {
            let (g, c) = tokio::join!(mr::modrinth_tags_with(&app2.state, "game_version".into()), mr::modrinth_tags_with(&app2.state, "category".into()));
            (g.ok(), c.ok())
        },
        |ui, (games, cats)| {
            if let Some(games) = games {
                let releases: Vec<String> = games.iter().filter(|t| t.version_type.as_deref() == Some("release")).take(60).map(|t| t.name.clone()).collect();
                let current = {
                    let d = Discover::get(ui);
                    let gv = d.get_game_version();
                    st(|s| if gv > 0 { s.game_versions.get(gv as usize - 1).cloned() } else { None })
                };
                let index = st(|s| {
                    s.game_versions = releases;
                    if let Some(c) = &current {
                        if !s.game_versions.contains(c) {
                            s.game_versions.insert(0, c.clone());
                        }
                    }
                    current.and_then(|c| s.game_versions.iter().position(|g| *g == c))
                });
                set_game_versions(ui);
                Discover::get(ui).set_game_version(index.map(|i| i as i32 + 1).unwrap_or(0));
            }
            if let Some(cats) = cats {
                st(|s| s.category_tags = cats);
                set_categories(ui);
            }
        },
    );
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let d = Discover::get(ui);
    d.set_hits(ModelRc::from(hits()));
    d.set_p_versions(ModelRc::from(VERS.with(|m| m.clone())));
    d.set_updates(ModelRc::from(UPDS.with(|m| m.clone())));

    {
        let app = app.clone();
        ctx::on_page(move |ui, page| {
            if page != "discover" {
                return;
            }
            let first = st(|s| !std::mem::replace(&mut s.started, true));
            // "Add content" on an instance page names the instance and the kind of content to show.
            let prefer = crate::instance_page::target_instance();
            let kind = crate::instance_page::target_kind();
            crate::instance_page::clear_target();
            let section = kind.and_then(|k| TYPES.iter().position(|t| *t == k)).map(|i| i as i32);
            refresh_targets(&app, ui, prefer);
            if first {
                load_tags(&app);
            }
            if let Some(section) = section {
                set_section(&app, ui, section);
            } else if first {
                apply_target_filters(ui);
                set_categories(ui);
                run_search(&app, ui, 0);
            } else if Discover::get(ui).get_section() == UPDATES {
                load_updates(&app, ui);
            }
        });
    }

    macro_rules! on {
        ($setter:ident, |$app:ident, $ui:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let a = app.clone();
            d.$setter(move |$($arg: $ty),*| {
                let $app = &a;
                if let Some(ui) = a.weak.upgrade() {
                    let $ui = &ui;
                    $body
                }
            });
        }};
    }

    on!(on_set_section, |app, ui, i: i32| { set_section(app, ui, i) });
    on!(on_search, |app, ui, _text: SharedString| {
        // Debounced: search once typing pauses.
        let a = app.clone();
        let weak = ui.as_weak();
        TIMER.with(|t| {
            t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(300), move || {
                if let Some(ui) = weak.upgrade() {
                    run_search(&a, &ui, 0);
                }
            })
        });
    });
    on!(on_set_sort, |app, ui, _i: i32| { run_search(app, ui, 0) });
    on!(on_set_game_version, |app, ui, _i: i32| { run_search(app, ui, 0) });
    on!(on_set_loader, |app, ui, _i: i32| { run_search(app, ui, 0) });
    on!(on_toggle_category, |app, ui, i: i32| {
        st(|s| {
            if let Some(name) = s.cats_shown.get(i as usize).cloned() {
                if let Some(at) = s.cats_on.iter().position(|c| *c == name) {
                    s.cats_on.remove(at);
                } else {
                    s.cats_on.push(name);
                }
            }
        });
        set_categories(ui);
        run_search(app, ui, 0);
    });
    on!(on_clear_categories, |app, ui| {
        st(|s| s.cats_on.clear());
        set_categories(ui);
        run_search(app, ui, 0);
    });
    on!(on_reset_filters, |app, ui| {
        st(|s| s.cats_on.clear());
        set_categories(ui);
        let d = Discover::get(ui);
        d.set_game_version(0);
        d.set_loader(0);
        run_search(app, ui, 0);
    });
    on!(on_go_page, |app, ui, page: i32| {
        if page >= 1 && page <= Discover::get(ui).get_pages() {
            run_search(app, ui, page as u32 - 1);
        }
    });
    on!(on_retry, |app, ui| { run_search(app, ui, st(|s| s.page)) });
    on!(on_open, |app, ui, i: i32| {
        let Some(h) = st(|s| s.raw.get(i as usize).cloned()) else { return };
        let head = hits().row_data(i as usize).unwrap_or_default();
        open_project(app, ui, h.project_id, head, h.icon_url);
    });
    on!(on_install, |app, ui, i: i32| { install_hit(app, ui, i as usize) });
    on!(on_set_target, |app, ui, _i: i32| {
        target_changed(app, ui, true);
        if Discover::get(ui).get_project_open() {
            fill_versions(app, ui);
        }
    });
    on!(on_back, |_app, ui| {
        st(|s| {
            s.p_gen += 1;
            s.project = None;
        });
        Discover::get(ui).set_project_open(false);
    });
    on!(on_p_retry, |app, ui| {
        let d = Discover::get(ui);
        let head = d.get_project();
        open_project(app, ui, head.id.to_string(), head, None);
    });
    on!(on_p_install, |app, ui| {
        let Some(p) = st(|s| s.project.clone()) else { return };
        if p.project_type == "modpack" {
            open_pack(app, ui, p.id, p.title, p.icon_url, None);
        } else {
            install_content(app, ui, p.id, p.project_type, p.title, None);
        }
    });
    on!(on_p_install_version, |app, ui, i: i32| {
        let Some((p, v)) = st(|s| s.project.clone().zip(s.versions.get(i as usize).cloned())) else { return };
        if p.project_type == "modpack" {
            open_pack(app, ui, p.id, p.title, p.icon_url, Some(v.id));
        } else {
            install_content(app, ui, p.id, p.project_type, p.title, Some(v.id));
        }
    });
    on!(on_p_gallery_step, |app, ui, step: i32| {
        st(|s| {
            let n = s.project.as_ref().map(|p| p.gallery.len()).unwrap_or(0) as i32;
            if n > 0 {
                s.gallery = (s.gallery as i32 + step).rem_euclid(n) as usize;
            }
        });
        show_gallery(app, ui);
    });
    on!(on_p_open_web, |_app, ui| {
        let Some(p) = st(|s| s.project.clone()) else { return };
        let slug = if p.slug.is_empty() { p.id.clone() } else { p.slug.clone() };
        if let Err(e) = system::open_url_with(&format!("https://modrinth.com/{}/{}", p.project_type, slug)) {
            ctx::toast(ui, "error", "Couldn't open the browser", &ctx::err(&e));
        }
    });
    on!(on_u_refresh, |app, ui| { load_updates(app, ui) });
    on!(on_u_update, |app, ui, i: i32| { update_one(app, ui, i as usize) });
    on!(on_u_update_all, |app, ui| { update_all(app, ui) });
    on!(on_pack_version_changed, |_app, ui, _i: i32| { pack_info(ui) });
    on!(on_pack_create, |app, ui| { create_pack(app, ui) });
    on!(on_pack_close, |_app, ui| {
        st(|s| s.pack = None);
        Discover::get(ui).set_pack_open(false);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_around_the_current_one() {
        assert_eq!(page_buttons(1, 1), [1]);
        assert_eq!(page_buttons(3, 7), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(page_buttons(1, 90), [1, 2, 3, 4, 5, 0, 90]);
        assert_eq!(page_buttons(5, 90), [1, 0, 4, 5, 6, 0, 90]);
        assert_eq!(page_buttons(88, 90), [1, 0, 86, 87, 88, 89, 90]);
        for p in 1..=90 {
            assert!(page_buttons(p, 90).contains(&(p as i32)));
        }
    }

    #[test]
    fn markdown_reads_simply() {
        let blocks = md_blocks("# Title\n\nSome **bold** [link](https://x.y) text.\n\n- one\n- two\n\n![img](a.png)\n\n<p align=\"center\">Hi<br>there</p>");
        let kinds: Vec<String> = blocks.iter().map(|b| b.kind.to_string()).collect();
        assert_eq!(kinds, ["h1", "p", "li", "li", "p"]);
        assert_eq!(blocks[1].text.as_str(), "Some bold link text.");
        assert_eq!(blocks[4].text.as_str(), "Hi there");
    }
}
