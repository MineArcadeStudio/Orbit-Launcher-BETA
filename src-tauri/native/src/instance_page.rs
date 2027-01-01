//! One instance's page: its icon, name and Play up top, and the Content, Worlds, Servers,
//! Screenshots, Logs and Settings tabs. Opened with `Nav.open-instance(id)`.
//!
//! Each tab loads the first time it's shown and again from its refresh button. Results that
//! come back for an instance the page no longer shows are dropped (`Page::gen`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::commands::backups::WorldsOverview;
use orbit_launcher_lib::commands::instance::ContentEntry;
use orbit_launcher_lib::commands::{backups, instance as inst, launch, scan, screenshots, servers, system};
use orbit_launcher_lib::core::instance::{game_dir, Instance, LoaderKind, QuickPlay};
use orbit_launcher_lib::core::screenshots::Screenshot;
use orbit_launcher_lib::core::servers::ServerEntry;
use slint::{ComponentHandle, Global, Image, Model, ModelRc, SharedString, VecModel};

use crate::pictures::{self, Source};
use crate::ctx::{self, ago, loader_label, size_label, App};
use crate::{
    lobby, AppWindow, BackupRow, ContentRow, InstPage, LoaderChoice, LogLine, Lobby, Nav, ScanRow, ServerRow, ShotItem,
    WorldRow,
};

const TAB_CONTENT: i32 = 0;
const TAB_WORLDS: i32 = 1;
const TAB_SERVERS: i32 = 2;
const TAB_SHOTS: i32 = 3;
const TAB_LOGS: i32 = 4;
const TAB_SETTINGS: i32 = 5;

/// Lines kept per instance in the console.
const LOG_LIMIT: usize = 2000;

// ---------------------------------------------------------------------------
// For Discover: where "Add content" should install

static TARGET: Mutex<Option<(String, String)>> = Mutex::new(None);

/// The instance Discover should install into, when it was opened from an instance page's
/// "Add content" (None otherwise). The Play page's selection is moved to it as well.
#[allow(dead_code)] // for Discover to read
pub fn target_instance() -> Option<String> {
    TARGET.lock().unwrap().as_ref().map(|t| t.0.clone())
}

/// The kind of content that instance page was showing: mod, resourcepack, shader or datapack.
#[allow(dead_code)] // for Discover to read
pub fn target_kind() -> Option<String> {
    TARGET.lock().unwrap().as_ref().map(|t| t.1.clone())
}

/// Forget the target once Discover has used it.
#[allow(dead_code)] // for Discover to call
pub fn clear_target() {
    *TARGET.lock().unwrap() = None;
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Page state (UI thread only)

#[derive(Default)]
struct Page {
    id: String,
    gen: u64,
    instance: Option<Instance>,
    loaded: [bool; 6],
    // content
    content: Vec<ContentEntry>,
    busy: HashSet<String>,
    query: String,
    icons: HashMap<String, Image>,
    asked_icons: HashSet<String>,
    // worlds
    worlds: Option<WorldsOverview>,
    world_icons: HashMap<String, Image>,
    // servers
    saved: Vec<ServerEntry>,
    draft: Vec<ServerEntry>,
    servers_path: String,
    // screenshots
    shots: Vec<Screenshot>,
    shots_dir: String,
    thumbs: HashMap<String, Image>,
    // logs: which line source the console shows
    from_file: bool,
    // settings
    save_timer: Option<slint::Timer>,
    saving: bool,
    save_again: bool,
    loader_versions: Vec<String>,
    // a world or server launch started from here
    launching: bool,
}

struct Models {
    content: Rc<VecModel<ContentRow>>,
    worlds: Rc<VecModel<WorldRow>>,
    backups: Rc<VecModel<BackupRow>>,
    servers: Rc<VecModel<ServerRow>>,
    shots: Rc<VecModel<ShotItem>>,
    log: Rc<VecModel<LogLine>>,
    scan: Rc<VecModel<ScanRow>>,
    loaders: Rc<VecModel<LoaderChoice>>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::new(Page::default());
    static MODELS: RefCell<Option<Rc<Models>>> = const { RefCell::new(None) };
    // Console lines per instance, kept while the launcher runs (tone, text).
    static CONSOLE: RefCell<HashMap<String, VecDeque<(i32, String)>>> = RefCell::new(HashMap::new());
}

fn page<R>(f: impl FnOnce(&mut Page) -> R) -> R {
    PAGE.with(|p| f(&mut p.borrow_mut()))
}

fn models() -> Rc<Models> {
    MODELS.with(|m| m.borrow().clone().expect("instance page models"))
}

/// The id and generation the page shows right now; results for anything else are dropped.
fn current() -> (String, u64) {
    page(|p| (p.id.clone(), p.gen))
}

fn still(gen: u64) -> bool {
    page(|p| p.gen == gen)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn duration_label(secs: u64) -> String {
    let mins = secs / 60;
    match mins {
        0 => "under a minute".into(),
        1..=59 => format!("{mins} min"),
        _ if mins % 60 == 0 || mins >= 600 => format!("{} h", mins / 60),
        _ => format!("{} h {} min", mins / 60, mins % 60),
    }
}

pub fn reveal(app: &Arc<App>, path: String) {
    let app2 = app.clone();
    app.spawn(async move { system::system_reveal_with(&app2.state, path).await.map_err(ctx::err) }, |ui, r| {
        if let Err(e) = r {
            ctx::toast(ui, "error", "Couldn't open the folder", &e);
        }
    });
}

// ---------------------------------------------------------------------------
// Opening the page and the header

fn open(app: &Arc<App>, ui: &AppWindow) {
    let id = Nav::get(ui).get_instance_id().to_string();
    let p = InstPage::get(ui);
    let same = page(|pg| pg.id == id && pg.instance.is_some());
    if !same {
        flush_save(app);
        page(|pg| {
            // Images already made are kept; everything else starts over.
            let fresh = Page { id: id.clone(), gen: pg.gen + 1, icons: std::mem::take(&mut pg.icons), thumbs: std::mem::take(&mut pg.thumbs), ..Page::default() };
            *pg = fresh;
        });
        let m = models();
        for model in [&m.content as &dyn ClearModel, &m.worlds, &m.backups, &m.servers, &m.shots, &m.log, &m.scan, &m.loaders] {
            model.clear_rows();
        }
        p.set_tab(TAB_CONTENT);
        p.set_content_filter(0);
        p.set_content_query("".into());
        p.set_viewer(-1);
        p.set_scan_open(false);
        p.set_content_state("loading".into());
        p.set_worlds_state("loading".into());
        p.set_servers_state("loading".into());
        p.set_shots_state("loading".into());
        p.set_servers_dirty(false);
        p.set_log_count(0);
        p.set_state("loading".into());
    }
    match app.block(inst::instance_get_with(&app.state, id.clone())) {
        Ok(instance) => {
            page(|pg| pg.instance = Some(instance.clone()));
            draw_header(ui, &instance);
            if !same {
                fill_settings(ui, &instance);
                show_console(ui);
            }
            p.set_state("ready".into());
            update_running(app, ui);
            load_tab(app, ui, p.get_tab(), same);
        }
        Err(e) => {
            p.set_error(ctx::err(e).into());
            p.set_state("error".into());
        }
    }
}

trait ClearModel {
    fn clear_rows(&self);
}
impl<T: Clone + 'static> ClearModel for Rc<VecModel<T>> {
    fn clear_rows(&self) {
        self.set_vec(Vec::new());
    }
}

fn draw_header(ui: &AppWindow, instance: &Instance) {
    let p = InstPage::get(ui);
    p.set_name(instance.name.clone().into());
    let mut line = format!("{} {}", loader_label(instance.loader.as_str()), instance.game_version);
    if instance.loader != LoaderKind::Vanilla {
        match &instance.loader_version {
            Some(v) => line += &format!(" · loader {v}"),
            None => line += " · loader not installed yet",
        }
    }
    p.set_version_line(line.into());
    let last = instance.last_played.as_deref().map(ago).filter(|w| !w.is_empty());
    let meta = match (instance.play_time_secs, last) {
        (0, None) => "Not played yet".to_string(),
        (0, Some(when)) => format!("Last played {when}"),
        (secs, None) => format!("{} played", duration_label(secs)),
        (secs, Some(when)) => format!("{} played · last played {when}", duration_label(secs)),
    };
    p.set_meta_line(meta.into());
    draw_icon(ui, instance);
}

/// The instance's own icon, or its letter.
fn draw_icon(ui: &AppWindow, instance: &Instance) {
    let p = InstPage::get(ui);
    let icon = pictures::get(&instance.id).icon;
    p.set_has_icon(icon.is_some());
    p.set_icon(icon.unwrap_or_default());
    p.set_own_icon(instance.icon.is_some());
    p.set_letter(Source { icon: instance.icon.clone(), ..Default::default() }.letter(&instance.name).into());
}

/// An instance's pictures arrived or changed: redraw the header if its page is open.
pub fn picture_changed(ui: &AppWindow, id: &str) {
    if let Some(i) = page(|pg| pg.instance.clone()).filter(|i| i.id == id) {
        draw_icon(ui, &i);
    }
}

fn save_icon(app: &Arc<App>, ui: &AppWindow, pick: bool) {
    let (id, gen) = current();
    let dialog = if pick {
        let Some(d) = with_parent(ui, rfd::AsyncFileDialog::new().set_title("Choose a picture").add_filter("Pictures", &["png", "jpg", "jpeg", "webp", "gif"])) else { return };
        Some(d)
    } else {
        None
    };
    let app2 = app.clone();
    app.spawn(
        async move {
            let icon = match dialog {
                Some(d) => {
                    let path = d.pick_file().await?.path().to_path_buf();
                    let readable = tokio::fs::read(&path).await.is_ok_and(|b| image::load_from_memory(&b).is_ok());
                    if !readable {
                        return Some(Err("Orbit couldn't read that file as a picture.".to_string()));
                    }
                    Some(path.to_string_lossy().to_string())
                }
                None => None,
            };
            let mut instance = match inst::instance_get_with(&app2.state, id).await {
                Ok(i) => i,
                Err(e) => return Some(Err(ctx::err(e))),
            };
            instance.icon = icon;
            Some(inst::instance_update_with(&app2.state, instance).await.map_err(ctx::err))
        },
        move |ui, r| match r {
            None => {}
            Some(Ok(updated)) => {
                if still(gen) {
                    draw_icon(ui, &updated);
                    page(|pg| pg.instance = Some(updated));
                }
                lobby::refresh();
            }
            Some(Err(e)) => {
                ctx::toast(ui, "error", "Couldn't change the icon", &e);
            }
        },
    );
}

fn update_running(app: &Arc<App>, ui: &AppWindow) {
    let (id, _) = current();
    if id.is_empty() {
        return;
    }
    let running = app.block(launch::running_with(&app.state)).contains(&id);
    let lobby_starting = Lobby::get(ui).get_play_state() == "starting" && lobby::selected().map(|r| r.id) == Some(id.clone());
    let p = InstPage::get(ui);
    let was = p.get_running();
    p.set_running(running);
    p.set_launching(!running && (lobby_starting || page(|pg| pg.launching)));
    if was != running {
        let note = if running { "Live output from the game" } else if p.get_log_count() > 0 { "Output from the last launch" } else { "" };
        p.set_log_note(note.into());
    }
}

/// Start the game straight into a world or a server.
fn launch_into(app: &Arc<App>, ui: &AppWindow, quick: QuickPlay) {
    let (id, _) = current();
    lobby::select_id(app, &id);
    page(|pg| pg.launching = true);
    update_running(app, ui);
    let app2 = app.clone();
    app.spawn(
        async move { launch::launch_with(&app2.host, &app2.state, id, Some(quick)).await.map(|_| ()).map_err(ctx::err) },
        {
            let app = app.clone();
            move |ui, r| {
                page(|pg| pg.launching = false);
                if let Err(e) = r {
                    ctx::toast(ui, "error", "Couldn't start the game", &e);
                }
                ctx::progress(ui, "", -1.0);
                lobby::refresh();
                update_running(&app, ui);
            }
        },
    );
}

fn back(app: &Arc<App>, ui: &AppWindow) {
    flush_save(app);
    let nav = Nav::get(ui);
    let to = nav.get_back_page();
    nav.invoke_show(if to.is_empty() || to == "instance" { "play".into() } else { to });
}

// ---------------------------------------------------------------------------
// Tabs

fn load_tab(app: &Arc<App>, ui: &AppWindow, tab: i32, again: bool) {
    let loaded = page(|pg| pg.loaded.get(tab as usize).copied().unwrap_or(true));
    if loaded && !again {
        return;
    }
    page(|pg| {
        if let Some(s) = pg.loaded.get_mut(tab as usize) {
            *s = true;
        }
    });
    match tab {
        TAB_CONTENT => load_content(app, ui, loaded),
        TAB_WORLDS => load_worlds(app, ui, loaded),
        TAB_SERVERS => {
            // Unsaved edits stay.
            if !loaded || page(|pg| pg.saved == pg.draft) {
                load_servers(app, ui, loaded)
            }
        }
        TAB_SHOTS => load_shots(app, ui, loaded),
        TAB_LOGS => {
            if InstPage::get(ui).get_log_count() == 0 {
                load_log(app, ui, true);
            }
        }
        TAB_SETTINGS => {
            if !loaded {
                load_loader_versions(app, ui);
            }
        }
        _ => {}
    }
}

// ---------- content ----------

const KINDS: [(&str, &str, &str); 4] = [("mod", "Mods", "mods"), ("resourcepack", "Resource packs", "resourcepacks"), ("shader", "Shaders", "shaderpacks"), ("datapack", "Data packs", "datapacks")];

fn display_name(e: &ContentEntry) -> String {
    e.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| e.name.trim_end_matches(".disabled").to_string())
}

fn load_content(app: &Arc<App>, ui: &AppWindow, quiet: bool) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    if !quiet || p.get_content_state() != "ready" {
        p.set_content_state("loading".into());
    }
    let missing = app.block(inst::instance_get_with(&app.state, id.clone())).map(|i| i.missing_files.len()).unwrap_or(0);
    crate::missing::show_on_page(ui, missing);
    let app2 = app.clone();
    app.spawn(async move { inst::instance_content_with(&app2.state, id).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            if !still(gen) {
                return;
            }
            let p = InstPage::get(ui);
            match r {
                Ok(list) => {
                    page(|pg| pg.content = list);
                    p.set_content_state("ready".into());
                    draw_content(ui);
                    fetch_icons(&app);
                }
                Err(e) => {
                    if quiet && p.get_content_state() == "ready" {
                        ctx::toast(ui, "error", "Couldn't reload the content list", &e);
                    } else {
                        p.set_content_error(e.into());
                        p.set_content_state("error".into());
                    }
                }
            }
        }
    });
}

/// The instance whose page is open, if one is.
pub fn open_id() -> Option<String> {
    page(|pg| pg.instance.as_ref().map(|i| i.id.clone()))
}

/// Files were added to an instance somewhere else: reload its list if its page is open.
pub fn content_changed(app: &Arc<App>, ui: &AppWindow, id: &str) {
    if Nav::get(ui).get_page() == "instance" && open_id().as_deref() == Some(id) {
        load_content(app, ui, true);
    }
}

fn draw_content(ui: &AppWindow) {
    let p = InstPage::get(ui);
    let filter = p.get_content_filter();
    let rows = page(|pg| {
        let needle = pg.query.trim().to_lowercase();
        let mut shown: Vec<&ContentEntry> = pg
            .content
            .iter()
            .filter(|e| filter == 0 || KINDS.get(filter as usize - 1).map(|k| k.0) == Some(e.kind.as_str()))
            .filter(|e| needle.is_empty() || display_name(e).to_lowercase().contains(&needle) || e.name.to_lowercase().contains(&needle))
            .collect();
        shown.sort_by_key(|e| display_name(e).to_lowercase());
        let row = |e: &ContentEntry| {
            let icon = e.icon_url.as_ref().and_then(|u| pg.icons.get(u)).cloned();
            let sub = if e.title.is_some() { format!("{} · {}", e.name, size_label(e.size)) } else { format!("{} · local file", size_label(e.size)) };
            ContentRow {
                path: e.path.clone().into(),
                title: display_name(e).into(),
                sub: sub.into(),
                kind: e.kind.clone().into(),
                enabled: e.enabled,
                busy: pg.busy.contains(&e.path),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
                header: false,
            }
        };
        let mut rows = Vec::new();
        if filter == 0 {
            for (kind, label, _) in KINDS {
                let group: Vec<&&ContentEntry> = shown.iter().filter(|e| e.kind == kind).collect();
                if group.is_empty() {
                    continue;
                }
                rows.push(ContentRow { title: format!("{label}  {}", group.len()).into(), header: true, ..Default::default() });
                rows.extend(group.into_iter().map(|e| row(e)));
            }
        } else {
            rows.extend(shown.into_iter().map(row));
        }
        (rows, pg.content.len())
    });
    p.set_content_total(rows.1 as i32);
    models().content.set_vec(rows.0);
}

/// Project icons, fetched once per address and shrunk off the UI thread.
fn fetch_icons(app: &Arc<App>) {
    let (_, gen) = current();
    let urls: Vec<String> = page(|pg| {
        let mut urls = Vec::new();
        for e in &pg.content {
            if let Some(u) = &e.icon_url {
                if !pg.icons.contains_key(u) && pg.asked_icons.insert(u.clone()) {
                    urls.push(u.clone());
                }
            }
        }
        urls
    });
    for url in urls {
        let app2 = app.clone();
        let u = url.clone();
        app.spawn(async move { ctx::fetch_thumb(&app2.state.http, &u, 76).await }, move |ui, px| {
            let Some(px) = px else { return };
            page(|pg| pg.icons.insert(url, Image::from_rgba8(px)));
            if still(gen) {
                draw_content(ui);
            }
        });
    }
}

fn toggle_content(app: &Arc<App>, ui: &AppWindow, path: String, enabled: bool) {
    let (id, gen) = current();
    page(|pg| pg.busy.insert(path.clone()));
    draw_content(ui);
    let app2 = app.clone();
    let p2 = path.clone();
    app.spawn(async move { inst::instance_toggle_content_with(&app2.state, id, p2, enabled).await.map_err(ctx::err) }, move |ui, r| {
        page(|pg| {
            pg.busy.remove(&path);
            if let (Ok(new_path), true) = (&r, pg.gen == gen) {
                if let Some(e) = pg.content.iter_mut().find(|e| e.path == path) {
                    e.name = std::path::Path::new(new_path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    e.path = new_path.clone();
                    e.enabled = enabled;
                }
            }
        });
        if let Err(e) = &r {
            ctx::toast(ui, "error", if enabled { "Couldn't turn that on" } else { "Couldn't turn that off" }, e);
        }
        if still(gen) {
            draw_content(ui);
        }
    });
}

fn delete_content(app: &Arc<App>, ui: &AppWindow, path: String) {
    let (id, gen) = current();
    let name = page(|pg| pg.content.iter().find(|e| e.path == path).map(display_name)).unwrap_or_default();
    page(|pg| pg.busy.insert(path.clone()));
    draw_content(ui);
    let app2 = app.clone();
    let p2 = path.clone();
    app.spawn(async move { inst::instance_delete_content_with(&app2.state, id, p2).await.map_err(ctx::err) }, move |ui, r| {
        page(|pg| {
            pg.busy.remove(&path);
            if r.is_ok() && pg.gen == gen {
                pg.content.retain(|e| e.path != path);
            }
        });
        match r {
            Ok(()) => {
                ctx::toast(ui, "success", &format!("Deleted {name}"), "");
                lobby::refresh();
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't delete that file", &e);
            }
        }
        if still(gen) {
            draw_content(ui);
        }
    });
}

fn add_content(app: &Arc<App>, ui: &AppWindow) {
    let (id, _) = current();
    let filter = InstPage::get(ui).get_content_filter();
    let kind = if filter <= 1 { "mod" } else { KINDS[(filter - 1) as usize].0 };
    *TARGET.lock().unwrap() = Some((id.clone(), kind.into()));
    // Discover follows the Play page's selection, so it opens on this instance.
    lobby::select_id(app, &id);
    Nav::get(ui).invoke_show("discover".into());
}

fn add_files(app: &Arc<App>, ui: &AppWindow) {
    let (id, gen) = current();
    let filter = InstPage::get(ui).get_content_filter();
    let folder = if filter >= 1 { Some(KINDS[(filter - 1) as usize].2.to_string()) } else { None };
    let Some(dialog) = with_parent(ui, rfd::AsyncFileDialog::new().set_title("Add mods or packs").add_filter("Mods and packs", &["jar", "zip"])) else { return };
    let app2 = app.clone();
    app.spawn(
        async move {
            let files = dialog.pick_files().await.unwrap_or_default();
            let paths: Vec<String> = files.iter().map(|f| f.path().to_string_lossy().to_string()).collect();
            if paths.is_empty() {
                return None;
            }
            let picked = paths.len();
            Some((picked, inst::instance_import_files_with(&app2.state, id, paths, folder).await.map_err(ctx::err)))
        },
        {
            let app = app.clone();
            move |ui, r| {
                InstPage::get(ui).set_importing(false);
                let Some((picked, r)) = r else { return };
                match r {
                    Ok(done) => {
                        let n = done.added.len();
                        let mut body = Vec::new();
                        // "2 mods, 1 shader": where they went
                        let counts = [("mods", "mod", "mods"), ("resourcepacks", "resource pack", "resource packs"), ("shaderpacks", "shader", "shaders"), ("datapacks", "data pack", "data packs")]
                            .iter()
                            .map(|(folder, one, many)| (done.added.iter().filter(|f| f == folder).count(), one, many))
                            .filter(|(n, ..)| *n > 0)
                            .map(|(n, one, many)| plural(n, one, many))
                            .collect::<Vec<_>>();
                        if n > 0 {
                            body.push(format!("{}.", counts.join(", ")));
                        }
                        match done.unclear.as_slice() {
                            [] => {}
                            [one] => body.push(format!("{one} isn't a mod or a pack Orbit knows. If it is one, open its tab here and add it there.")),
                            more => body.push(format!("{} files aren't mods or packs Orbit knows. If they are, open their tab here and add them there.", more.len())),
                        }
                        let skipped = picked.saturating_sub(n + done.unclear.len());
                        if skipped > 0 {
                            body.push(format!("{} skipped: already here or not a .jar or .zip.", plural(skipped, "file", "files")));
                        }
                        if n > 0 {
                            ctx::toast(ui, "success", &format!("Added {}", plural(n, "file", "files")), &body.join(" "));
                            lobby::refresh();
                        } else {
                            ctx::toast(ui, "info", "Nothing was added", &body.join(" "));
                        }
                    }
                    Err(e) => {
                        ctx::toast(ui, "error", "Couldn't add those files", &e);
                    }
                }
                if still(gen) {
                    load_content(&app, ui, true);
                }
            }
        },
    );
    InstPage::get(ui).set_importing(true);
}

/// Native dialogs sit over the launcher window.
pub fn with_parent(ui: &AppWindow, dialog: rfd::AsyncFileDialog) -> Option<rfd::AsyncFileDialog> {
    use slint::winit_030::WinitWindowAccessor;
    let mut slot = Some(dialog);
    ui.window().with_winit_window(|w| {
        if let Some(d) = slot.take() {
            slot = Some(d.set_parent(w));
        }
    });
    slot
}

// ---------- worlds ----------

fn load_worlds(app: &Arc<App>, ui: &AppWindow, quiet: bool) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    if !quiet || p.get_worlds_state() != "ready" {
        p.set_worlds_state("loading".into());
    }
    let app2 = app.clone();
    app.spawn(async move { backups::worlds_overview_with(&app2.state, id).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            if !still(gen) {
                return;
            }
            let p = InstPage::get(ui);
            match r {
                Ok(overview) => {
                    set_overview(&app, ui, overview);
                    p.set_worlds_state("ready".into());
                }
                Err(e) => {
                    p.set_worlds_error(e.into());
                    p.set_worlds_state("error".into());
                }
            }
        }
    });
}

fn set_overview(app: &Arc<App>, ui: &AppWindow, overview: WorldsOverview) {
    page(|pg| pg.worlds = Some(overview));
    draw_worlds(ui);
    // World icons are small PNGs on disk; read them off the UI thread.
    let (_, gen) = current();
    let missing: Vec<(String, String)> = page(|pg| {
        pg.worlds
            .as_ref()
            .map(|o| o.worlds.iter().filter_map(|w| w.icon.clone().filter(|i| !pg.world_icons.contains_key(i)).map(|i| (w.name.clone(), i))).collect())
            .unwrap_or_default()
    });
    if missing.is_empty() {
        return;
    }
    app.spawn(
        async move {
            tokio::task::spawn_blocking(move || {
                missing.into_iter().filter_map(|(_, path)| std::fs::read(&path).ok().map(|b| (path, ctx::pixels(&ctx::decode(&b))))).collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        },
        move |ui, icons| {
            page(|pg| {
                for (path, px) in icons {
                    pg.world_icons.insert(path, Image::from_rgba8(px));
                }
            });
            if still(gen) {
                draw_worlds(ui);
            }
        },
    );
}

fn draw_worlds(ui: &AppWindow) {
    let p = InstPage::get(ui);
    let (worlds, backups, count) = page(|pg| {
        let Some(o) = &pg.worlds else { return (Vec::new(), Vec::new(), 0) };
        let worlds: Vec<WorldRow> = o
            .worlds
            .iter()
            .map(|w| {
                let icon = w.icon.as_ref().and_then(|i| pg.world_icons.get(i)).cloned();
                let played = w.modified.as_deref().map(ago).filter(|a| !a.is_empty()).map(|a| format!("played {a}")).unwrap_or_else(|| "never played".into());
                WorldRow { name: w.name.clone().into(), sub: format!("{} · {played}", size_label(w.size)).into(), has_icon: icon.is_some(), icon: icon.unwrap_or_default() }
            })
            .collect();
        let mut names: Vec<&str> = o.backups.iter().map(|b| b.world.as_str()).collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        let mut rows = Vec::new();
        for world in names {
            rows.push(BackupRow { world: world.into(), header: true, missing: !o.worlds.iter().any(|w| w.name == world), ..Default::default() });
            let mut list: Vec<_> = o.backups.iter().filter(|b| b.world == world).collect();
            list.sort_by(|a, b| b.created.cmp(&a.created));
            for b in list {
                let when = b.created.as_deref().map(ago).filter(|a| !a.is_empty()).unwrap_or_else(|| "unknown date".into());
                rows.push(BackupRow { name: b.name.clone().into(), world: world.into(), sub: format!("{} · {when}", size_label(b.size)).into(), header: false, missing: false });
            }
        }
        (worlds, rows, o.backups.len())
    });
    p.set_backup_count(count as i32);
    let m = models();
    m.worlds.set_vec(worlds);
    m.backups.set_vec(backups);
}

/// Back up, restore or delete: one at a time, with that row showing it's busy.
fn world_job<T: Send + 'static>(
    app: &Arc<App>,
    ui: &AppWindow,
    tag: String,
    job: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
    done: impl FnOnce(&Arc<App>, &AppWindow, T) + 'static,
) {
    let (_, gen) = current();
    InstPage::get(ui).set_worlds_busy(tag.into());
    let app2 = app.clone();
    app.spawn(job, move |ui, r| {
        InstPage::get(ui).set_worlds_busy("".into());
        match r {
            Ok(v) if still(gen) => done(&app2, ui, v),
            Ok(_) => {}
            Err(e) => {
                ctx::toast(ui, "error", "That didn't work", &e);
            }
        }
    });
}

fn backup_world(app: &Arc<App>, ui: &AppWindow, world: String) {
    let (id, _) = current();
    let app2 = app.clone();
    let w = world.clone();
    world_job(app, ui, format!("backup:{world}"), async move { backups::world_backup_create_with(&app2.state, id, w).await.map_err(ctx::err) }, move |app, ui, o| {
        ctx::toast(ui, "success", &format!("Backed up {world}"), "It's in the list of backups below.");
        set_overview(app, ui, o);
    });
}

fn restore_backup(app: &Arc<App>, ui: &AppWindow, file: String) {
    let (id, _) = current();
    let app2 = app.clone();
    let f = file.clone();
    world_job(app, ui, format!("restore:{file}"), async move { backups::world_backup_restore_with(&app2.state, id, f).await.map_err(ctx::err) }, |app, ui, r| {
        let body = match &r.safety {
            Some(safety) => format!("What it held before is saved as {safety}."),
            None => String::new(),
        };
        ctx::toast(ui, "success", &format!("Restored {}", r.world), &body);
        load_worlds(app, ui, true);
    });
}

fn delete_backup(app: &Arc<App>, ui: &AppWindow, file: String) {
    let (id, _) = current();
    let app2 = app.clone();
    let f = file.clone();
    world_job(app, ui, format!("delete:{file}"), async move { backups::world_backup_delete_with(&app2.state, id, f).await.map_err(ctx::err) }, move |app, ui, o| {
        ctx::toast(ui, "success", "Backup deleted", &file);
        set_overview(app, ui, o);
    });
}

// ---------- servers ----------

fn load_servers(app: &Arc<App>, ui: &AppWindow, quiet: bool) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    if !quiet || p.get_servers_state() != "ready" {
        p.set_servers_state("loading".into());
    }
    let app2 = app.clone();
    app.spawn(async move { servers::servers_list_with(&app2.state, id).await.map_err(ctx::err) }, move |ui, r| {
        if !still(gen) {
            return;
        }
        let p = InstPage::get(ui);
        match r {
            Ok(file) => {
                page(|pg| {
                    pg.saved = file.servers.clone();
                    pg.draft = file.servers;
                    pg.servers_path = file.path;
                });
                draw_servers(ui);
                p.set_servers_state("ready".into());
            }
            Err(e) => {
                p.set_servers_error(e.into());
                p.set_servers_state("error".into());
            }
        }
    });
}

fn draw_servers(ui: &AppWindow) {
    let p = InstPage::get(ui);
    let (rows, dirty, path) = page(|pg| {
        let rows: Vec<ServerRow> = pg
            .draft
            .iter()
            .map(|s| {
                let icon = s.icon.as_deref().and_then(base64_decode).map(|b| ctx::image_of(&ctx::decode(&b)));
                let mut sub = if s.address.is_empty() { "No address".to_string() } else { s.address.clone() };
                if s.hidden {
                    sub += " · hidden";
                }
                if s.accept_textures == Some(true) {
                    sub += " · server packs allowed";
                }
                ServerRow {
                    name: if s.name.is_empty() { s.address.clone() } else { s.name.clone() }.into(),
                    address: s.address.clone().into(),
                    sub: sub.into(),
                    has_icon: icon.is_some(),
                    icon: icon.unwrap_or_default(),
                    hidden: s.hidden,
                    textures: s.accept_textures == Some(true),
                }
            })
            .collect();
        (rows, pg.draft != pg.saved, pg.servers_path.clone())
    });
    p.set_servers_dirty(dirty);
    p.set_servers_path(path.into());
    models().servers.set_vec(rows);
}

fn server_apply(ui: &AppWindow, index: i32, name: &str, address: &str, hidden: bool, textures: bool) -> String {
    let address = address.trim();
    if address.is_empty() {
        return "Enter the server's address.".into();
    }
    if address.chars().any(char::is_whitespace) {
        return "Addresses can't have spaces, like play.example.com:25565.".into();
    }
    page(|pg| {
        let before = usize::try_from(index).ok().and_then(|i| pg.draft.get(i)).cloned();
        let accept = match &before {
            // The game's "ask me" (no choice yet) stays unless the switch changed.
            Some(b) if b.accept_textures.unwrap_or(false) == textures => b.accept_textures,
            _ if before.is_none() && !textures => None,
            _ => Some(textures),
        };
        let entry = ServerEntry {
            name: if name.trim().is_empty() { address.to_string() } else { name.trim().to_string() },
            address: address.to_string(),
            icon: before.as_ref().and_then(|b| b.icon.clone()),
            hidden,
            accept_textures: accept,
        };
        match usize::try_from(index).ok().filter(|&i| i < pg.draft.len()) {
            Some(i) => pg.draft[i] = entry,
            None => pg.draft.push(entry),
        }
    });
    draw_servers(ui);
    String::new()
}

fn save_servers(app: &Arc<App>, ui: &AppWindow) {
    let (id, gen) = current();
    let draft = page(|pg| pg.draft.clone());
    let p = InstPage::get(ui);
    p.set_servers_saving(true);
    let app2 = app.clone();
    app.spawn(async move { servers::servers_save_with(&app2.state, id, draft).await.map_err(ctx::err) }, move |ui, r| {
        InstPage::get(ui).set_servers_saving(false);
        match r {
            Ok(file) => {
                ctx::toast(ui, "success", &format!("Saved {}", plural(file.servers.len(), "server", "servers")), "They're in the game's multiplayer list.");
                if still(gen) {
                    page(|pg| {
                        pg.saved = file.servers.clone();
                        pg.draft = file.servers;
                        pg.servers_path = file.path;
                    });
                    draw_servers(ui);
                }
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't save the server list", &e);
            }
        }
    });
}

/// Standard base64 (server icons in servers.dat).
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

// ---------- screenshots ----------

fn load_shots(app: &Arc<App>, ui: &AppWindow, quiet: bool) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    if !quiet || p.get_shots_state() != "ready" {
        p.set_shots_state("loading".into());
    }
    let app2 = app.clone();
    app.spawn(async move { screenshots::screenshots_list_with(&app2.state, id).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            if !still(gen) {
                return;
            }
            let p = InstPage::get(ui);
            match r {
                Ok(file) => {
                    page(|pg| {
                        pg.shots = file.screenshots;
                        pg.shots_dir = if file.exists { file.path } else { String::new() };
                    });
                    draw_shots(ui);
                    p.set_shots_state("ready".into());
                    make_thumbs(&app);
                }
                Err(e) => {
                    p.set_shots_error(e.into());
                    p.set_shots_state("error".into());
                }
            }
        }
    });
}

fn shot_sub(s: &Screenshot) -> String {
    let when = s.taken.as_deref().map(ago).filter(|a| !a.is_empty()).unwrap_or_default();
    if when.is_empty() { size_label(s.size) } else { format!("{when} · {}", size_label(s.size)) }
}

fn draw_shots(_ui: &AppWindow) {
    let rows: Vec<ShotItem> = page(|pg| {
        pg.shots
            .iter()
            .map(|s| {
                let thumb = pg.thumbs.get(&s.path).cloned();
                ShotItem { name: s.name.clone().into(), sub: shot_sub(s).into(), ready: thumb.is_some(), thumb: thumb.unwrap_or_default() }
            })
            .collect()
    });
    models().shots.set_vec(rows);
}

/// Thumbnails, one after another on a worker thread (a 4K screenshot decodes to tens of MB),
/// each shown as soon as it's ready.
fn make_thumbs(app: &Arc<App>) {
    let (_, gen) = current();
    let todo: Vec<String> = page(|pg| pg.shots.iter().filter(|s| !pg.thumbs.contains_key(&s.path)).map(|s| s.path.clone()).collect());
    if todo.is_empty() {
        return;
    }
    let weak = app.weak.clone();
    app.rt.spawn_blocking(move || {
        for path in todo {
            let Ok(img) = image::open(&path) else { continue };
            let small = img.thumbnail(480, 270).to_rgba8();
            let px = ctx::pixels(&small);
            let ok = weak
                .upgrade_in_event_loop(move |ui| {
                    page(|pg| pg.thumbs.insert(path.clone(), Image::from_rgba8(px)));
                    if !still(gen) {
                        return;
                    }
                    let m = models();
                    let thumb = page(|pg| pg.thumbs.get(&path).cloned());
                    let index = page(|pg| pg.shots.iter().position(|s| s.path == path));
                    if let (Some(i), Some(thumb)) = (index, thumb) {
                        if let Some(mut row) = m.shots.row_data(i) {
                            row.thumb = thumb;
                            row.ready = true;
                            m.shots.set_row_data(i, row);
                        }
                    }
                    // a bigger copy for the viewer if it's waiting on this one
                    let p = InstPage::get(&ui);
                    if p.get_viewer() == index.map(|i| i as i32).unwrap_or(-2) && p.get_viewer_loading() {
                        if let Some(row) = m.shots.row_data(p.get_viewer() as usize) {
                            p.set_viewer_image(row.thumb);
                        }
                    }
                })
                .is_ok();
            if !ok {
                break;
            }
        }
    });
}

fn open_shot(app: &Arc<App>, ui: &AppWindow, index: i32) {
    let Some(shot) = page(|pg| pg.shots.get(index as usize).cloned()) else { return };
    let p = InstPage::get(ui);
    p.set_viewer(index);
    p.set_viewer_loading(true);
    p.set_viewer_image(page(|pg| pg.thumbs.get(&shot.path).cloned()).unwrap_or_default());
    let path = shot.path.clone();
    app.spawn(
        async move {
            tokio::task::spawn_blocking(move || {
                let img = image::open(&path).ok()?;
                let img = if img.width() > 2560 { img.resize(2560, 1440, image::imageops::FilterType::Triangle) } else { img };
                Some(ctx::pixels(&img.to_rgba8()))
            })
            .await
            .ok()
            .flatten()
        },
        move |ui, px| {
            let p = InstPage::get(ui);
            if p.get_viewer() != index {
                return;
            }
            p.set_viewer_loading(false);
            if let Some(px) = px {
                p.set_viewer_image(Image::from_rgba8(px));
            }
        },
    );
}

fn delete_shot(app: &Arc<App>, _ui: &AppWindow, name: String) {
    let (id, gen) = current();
    let app2 = app.clone();
    let n = name.clone();
    app.spawn(async move { screenshots::screenshot_delete_with(&app2.state, id, n).await.map_err(ctx::err) }, move |ui, r| match r {
        Ok(file) => {
            ctx::toast(ui, "success", "Screenshot deleted", &name);
            if still(gen) {
                let p = InstPage::get(ui);
                let viewer = p.get_viewer();
                page(|pg| pg.shots = file.screenshots);
                draw_shots(ui);
                let count = page(|pg| pg.shots.len()) as i32;
                if viewer >= 0 {
                    p.set_viewer(-1);
                    if count > 0 {
                        // stay in the viewer on the next one
                        let next = viewer.min(count - 1);
                        let app = app2_weak_app();
                        if let Some(app) = app {
                            open_shot(&app, ui, next);
                        }
                    }
                }
            }
        }
        Err(e) => {
            ctx::toast(ui, "error", "Couldn't delete the screenshot", &e);
        }
    });
}

// ---------- logs ----------

fn tone_of(line: &str, stderr: bool) -> i32 {
    if line.contains("/ERROR]") || line.contains("/FATAL]") || line.contains("FATAL") || (stderr && (line.contains("Exception") || line.trim_start().starts_with("at ") || line.starts_with("Caused by:"))) {
        2
    } else if line.contains("/WARN]") || line.contains("/WARNING]") {
        1
    } else if line.contains("/DEBUG]") {
        3
    } else {
        0
    }
}

/// Show the console lines kept for the page's instance.
fn show_console(ui: &AppWindow) {
    let (id, _) = current();
    let lines: Vec<LogLine> = CONSOLE.with(|c| c.borrow().get(&id).map(|q| q.iter().map(|(t, s)| LogLine { tone: *t, text: s.into() }).collect()).unwrap_or_default());
    let p = InstPage::get(ui);
    p.set_log_count(lines.len() as i32);
    models().log.set_vec(lines);
    p.set_log_note("".into());
}

fn load_log(app: &Arc<App>, ui: &AppWindow, quiet: bool) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    if p.get_log_loading() {
        return;
    }
    p.set_log_loading(true);
    let app2 = app.clone();
    let id2 = id.clone();
    app.spawn(
        async move {
            let state = app2.state.clone();
            tokio::task::spawn_blocking(move || launch::logs_with(&state, id2, Some(LOG_LIMIT)).map_err(ctx::err)).await.unwrap_or_else(|e| Err(ctx::err(e)))
        },
        move |ui, r| {
            let p = InstPage::get(ui);
            p.set_log_loading(false);
            if !still(gen) {
                return;
            }
            match r {
                Ok(Some(text)) => {
                    if p.get_running() && p.get_log_count() > 0 {
                        if !quiet {
                            ctx::toast(ui, "info", "The game is running", "Its live output is shown instead of the last log.");
                        }
                        return;
                    }
                    let lines: VecDeque<(i32, String)> = text.lines().filter(|l| !l.is_empty()).map(|l| (tone_of(l, false), l.to_string())).collect();
                    CONSOLE.with(|c| c.borrow_mut().insert(id, lines));
                    show_console(ui);
                    page(|pg| pg.from_file = true);
                    InstPage::get(ui).set_log_note(if p.get_running() { "Live output from the game" } else { "Output from the last launch" }.into());
                }
                Ok(None) => {
                    if !quiet {
                        ctx::toast(ui, "info", "No log yet", "This instance hasn't been played, so there's no log to show.");
                    }
                }
                Err(e) => {
                    if !quiet {
                        ctx::toast(ui, "error", "Couldn't read the last log", &e);
                    }
                }
            }
        },
    );
}

fn on_game_output(ui: &AppWindow, payload: &serde_json::Value) {
    let Some(id) = payload.get("instanceId").and_then(|v| v.as_str()) else { return };
    let line = payload.get("line").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let stderr = payload.get("stream").and_then(|v| v.as_str()) == Some("stderr");
    let tone = tone_of(&line, stderr);
    let (current_id, _) = current();
    let shown = current_id == id;
    // A new launch replaces whatever log was loaded from disk.
    let fresh = shown && page(|pg| std::mem::replace(&mut pg.from_file, false));
    CONSOLE.with(|c| {
        let mut c = c.borrow_mut();
        let q = c.entry(id.to_string()).or_default();
        if fresh {
            q.clear();
        }
        q.push_back((tone, line.clone()));
        while q.len() > LOG_LIMIT {
            q.pop_front();
        }
    });
    if !shown {
        return;
    }
    let m = models();
    if fresh {
        m.log.set_vec(Vec::new());
    }
    m.log.push(LogLine { tone, text: line.into() });
    while m.log.row_count() > LOG_LIMIT {
        m.log.remove(0);
    }
    let p = InstPage::get(ui);
    p.set_log_count(m.log.row_count() as i32);
    p.set_log_note("Live output from the game".into());
}

fn copy_log(ui: &AppWindow) {
    let (id, _) = current();
    let (text, n) = CONSOLE.with(|c| c.borrow().get(&id).map(|q| (q.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join("\r\n"), q.len())).unwrap_or_default());
    if n == 0 {
        return;
    }
    copy_text(ui, &text, &format!("Copied {}", plural(n, "line", "lines")));
}

/// Puts text on the clipboard and says so.
pub fn copy_text(ui: &AppWindow, text: &str, done: &str) {
    if clipboard::set(text) {
        ctx::toast(ui, "success", done, "");
    } else {
        ctx::toast(ui, "error", "Couldn't copy to the clipboard", "Another program may be using it. Try again.");
    }
}

// ---------- scan ----------

fn run_scan(app: &Arc<App>, ui: &AppWindow) {
    let (id, gen) = current();
    let p = InstPage::get(ui);
    p.set_scan_open(true);
    if p.get_scan_busy() {
        return;
    }
    p.set_scan_busy(true);
    let app2 = app.clone();
    app.spawn(async move { scan::scan_instance_with(&app2.state, id).await.map_err(ctx::err) }, move |ui, r| {
        let p = InstPage::get(ui);
        p.set_scan_busy(false);
        if !still(gen) {
            return;
        }
        use orbit_launcher_lib::core::scan::{ProvenanceStatus, Severity};
        match r {
            Ok(report) => {
                let title = if report.critical > 0 {
                    format!("{} {} like an account stealer", plural(report.critical, "file", "files"), if report.critical == 1 { "behaves" } else { "behave" })
                } else if report.warnings > 0 {
                    format!("Nothing dangerous. {} worth a look.", plural(report.warnings, "file is", "files are"))
                } else {
                    "No problems found".into()
                };
                let mut body = format!("Checked {} in {:.1} s.", plural(report.examined, "file", "files"), report.duration_ms as f64 / 1000.0);
                if report.critical > 0 {
                    body += " Delete the flagged files from the Content tab and change your Microsoft password.";
                }
                if !report.provenance_checked {
                    body += " Modrinth couldn't be reached, so files weren't matched against what their authors published.";
                }
                p.set_scan_title(title.into());
                p.set_scan_body(body.into());
                let rows: Vec<ScanRow> = report
                    .files
                    .iter()
                    .filter(|f| !f.findings.is_empty() || f.provenance.status == ProvenanceStatus::Unknown)
                    .map(|f| {
                        let (verdict, tone) = match f.severity() {
                            Some(Severity::Critical) => ("Dangerous", 2),
                            Some(Severity::Warning) => ("Worth a look", 1),
                            Some(Severity::Info) => ("Note", 0),
                            None => ("Not on Modrinth", 0),
                        };
                        let mut detail = f.findings.first().map(|x| x.summary.clone()).unwrap_or_else(|| "This file doesn't match anything published on Modrinth. That's normal for mods from elsewhere.".into());
                        if f.findings.len() > 1 {
                            detail += &format!(" (and {} more)", f.findings.len() - 1);
                        }
                        ScanRow { file: f.file.clone().into(), verdict: verdict.into(), detail: detail.into(), tone }
                    })
                    .collect();
                models().scan.set_vec(rows);
            }
            Err(e) => {
                p.set_scan_title("The scan couldn't finish".into());
                p.set_scan_body(e.into());
                models().scan.set_vec(Vec::new());
            }
        }
    });
}

// ---------- settings ----------

fn quick_play_index(q: &QuickPlay) -> (i32, String) {
    match q {
        QuickPlay::None => (0, String::new()),
        QuickPlay::Multiplayer { address } => (1, address.clone()),
        QuickPlay::Singleplayer { world } => (2, world.clone()),
        QuickPlay::SingleplayerContinue => (3, String::new()),
    }
}

fn fill_settings(ui: &AppWindow, i: &Instance) {
    let p = InstPage::get(ui);
    let s = &i.settings;
    p.set_total_mb((crate::total_memory_mb() as f32).clamp(2048.0, 65536.0));
    p.set_mem_max(s.memory_max as f32);
    p.set_mem_min(s.memory_min as f32);
    p.set_java_path(s.java_path.clone().unwrap_or_default().into());
    p.set_jvm_args(s.jvm_args.join("\n").into());
    p.set_game_args(s.game_args.join("\n").into());
    p.set_game_dir(s.game_dir.clone().unwrap_or_default().into());
    p.set_env_vars(s.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n").into());
    p.set_notes(i.notes.clone().unwrap_or_default().into());
    p.set_group(i.group.clone().unwrap_or_default().into());
    p.set_width_text(s.width.to_string().into());
    p.set_height_text(s.height.to_string().into());
    p.set_fullscreen(s.fullscreen);
    p.set_sync_options(s.sync_options);
    let (qp, qv) = quick_play_index(&s.quick_play);
    p.set_quick_play(qp);
    p.set_quick_value(qv.into());
    p.set_save_status("".into());
    p.set_save_problem(false);
    p.set_loader_name(if i.loader == LoaderKind::Vanilla { String::new() } else { loader_label(i.loader.as_str()) }.into());
    p.set_loader_installed(i.loader_version.clone().unwrap_or_else(|| "not yet".into()).into());
    p.set_loader_state("loading".into());
    p.set_loader_pick(-1);
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

fn snap(mb: f32) -> u32 {
    ((mb / 256.0).round() * 256.0).max(512.0) as u32
}

/// The instance as the settings tab would save it, or what's wrong with it.
fn collect(ui: &AppWindow) -> Option<Result<Instance, String>> {
    let p = InstPage::get(ui);
    let mut next = page(|pg| pg.instance.clone())?;
    let s = &mut next.settings;
    s.memory_max = snap(p.get_mem_max());
    s.memory_min = snap(p.get_mem_min());
    if s.memory_min > s.memory_max {
        return Some(Err("Minimum memory is above the maximum.".into()));
    }
    let java = p.get_java_path().trim().to_string();
    s.java_path = (!java.is_empty()).then_some(java);
    s.jvm_args = lines(&p.get_jvm_args());
    s.game_args = lines(&p.get_game_args());
    let dir = p.get_game_dir().trim().to_string();
    s.game_dir = (!dir.is_empty()).then_some(dir);
    let mut env = Vec::new();
    for line in lines(&p.get_env_vars()) {
        let Some((k, v)) = line.split_once('=') else { return Some(Err("Write variables as NAME=value, one per line.".into())) };
        let k = k.trim();
        if k.is_empty() || k.chars().any(char::is_whitespace) {
            return Some(Err("Variable names can't be empty or have spaces.".into()));
        }
        env.push((k.to_string(), v.to_string()));
    }
    s.env = env;
    let (Ok(w), Ok(h)) = (p.get_width_text().trim().parse::<u32>(), p.get_height_text().trim().parse::<u32>()) else {
        return Some(Err("The window size needs two numbers.".into()));
    };
    if w < 320 || h < 240 {
        return Some(Err("The window needs to be at least 320 × 240.".into()));
    }
    s.width = w;
    s.height = h;
    s.fullscreen = p.get_fullscreen();
    s.sync_options = p.get_sync_options();
    let value = p.get_quick_value().trim().to_string();
    s.quick_play = match p.get_quick_play() {
        1 if value.is_empty() => return Some(Err("Enter a server address for when the game starts.".into())),
        2 if value.is_empty() => return Some(Err("Enter a world for when the game starts.".into())),
        1 => QuickPlay::Multiplayer { address: value },
        2 => QuickPlay::Singleplayer { world: value },
        3 => QuickPlay::SingleplayerContinue,
        _ => QuickPlay::None,
    };
    let notes = p.get_notes().to_string();
    next.notes = (!notes.trim().is_empty()).then_some(notes);
    let group = p.get_group().trim().to_string();
    next.group = (!group.is_empty()).then_some(group);
    Some(Ok(next))
}

fn same_settings(a: &Instance, b: &Instance) -> bool {
    serde_json::to_value(&a.settings).ok() == serde_json::to_value(&b.settings).ok() && a.notes == b.notes && a.group == b.group
}

fn settings_changed(app: &Arc<App>, ui: &AppWindow) {
    let p = InstPage::get(ui);
    page(|pg| pg.save_timer = None);
    match collect(ui) {
        None => {}
        Some(Err(problem)) => {
            p.set_save_status(problem.into());
            p.set_save_problem(true);
        }
        Some(Ok(next)) => {
            p.set_save_problem(false);
            if page(|pg| pg.instance.as_ref().is_some_and(|i| same_settings(i, &next))) {
                if !page(|pg| pg.saving) {
                    p.set_save_status("".into());
                }
                return;
            }
            p.set_save_status("Saving…".into());
            let timer = slint::Timer::default();
            let app = app.clone();
            timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(600), move || {
                page(|pg| pg.save_timer = None);
                if let Some(ui) = app.weak.upgrade() {
                    save_settings(&app, &ui);
                }
            });
            page(|pg| pg.save_timer = Some(timer));
        }
    }
}

fn save_settings(app: &Arc<App>, ui: &AppWindow) {
    if page(|pg| {
        if pg.saving {
            pg.save_again = true;
        }
        pg.saving
    }) {
        return;
    }
    let Some(Ok(next)) = collect(ui) else { return };
    let (_, gen) = current();
    page(|pg| pg.saving = true);
    let app2 = app.clone();
    app.spawn(async move { inst::instance_update_with(&app2.state, next).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            page(|pg| pg.saving = false);
            let p = InstPage::get(ui);
            match r {
                Ok(saved) => {
                    if still(gen) {
                        page(|pg| pg.instance = Some(saved));
                        p.set_save_status("All changes saved".into());
                        p.set_save_problem(false);
                    }
                    lobby::refresh();
                }
                Err(e) => {
                    if still(gen) && Nav::get(ui).get_page() == "instance" {
                        p.set_save_status(format!("Couldn't save: {e}").into());
                        p.set_save_problem(true);
                    } else {
                        ctx::toast(ui, "error", "Couldn't save the instance settings", &e);
                    }
                }
            }
            if page(|pg| std::mem::take(&mut pg.save_again)) {
                save_settings(&app, ui);
            }
        }
    });
}

/// Leaving the page saves right away instead of waiting for the timer.
fn flush_save(app: &Arc<App>) {
    if page(|pg| pg.save_timer.take().is_some()) {
        if let Some(ui) = app.weak.upgrade() {
            save_settings(app, &ui);
        }
    }
}

fn load_loader_versions(app: &Arc<App>, ui: &AppWindow) {
    let Some(instance) = page(|pg| pg.instance.clone()) else { return };
    if instance.loader == LoaderKind::Vanilla {
        return;
    }
    let (_, gen) = current();
    InstPage::get(ui).set_loader_state("loading".into());
    let app2 = app.clone();
    let game = instance.game_version.clone();
    let loader = instance.loader;
    app.spawn(
        async move { orbit_launcher_lib::core::minecraft::loader::list_loader_versions(&app2.state.http, loader, &game).await.map_err(ctx::err) },
        move |ui, r| {
            if !still(gen) {
                return;
            }
            let p = InstPage::get(ui);
            match r {
                Ok(list) if !list.is_empty() => {
                    let installed = page(|pg| pg.instance.as_ref().and_then(|i| i.loader_version.clone()));
                    page(|pg| pg.loader_versions = list.iter().map(|v| v.version.clone()).collect());
                    draw_loader_choices(ui, &list.iter().map(|v| (v.version.clone(), v.stable)).collect::<Vec<_>>(), installed.as_deref());
                    let pick = installed
                        .as_ref()
                        .and_then(|iv| list.iter().position(|v| &v.version == iv))
                        .or_else(|| list.iter().position(|v| v.stable))
                        .unwrap_or(0);
                    p.set_loader_pick(pick as i32);
                    p.set_loader_state("ready".into());
                }
                Ok(_) => {
                    p.set_loader_error(format!("there are no {} builds for Minecraft {}", loader_label(loader.as_str()), instance.game_version).into());
                    p.set_loader_state("error".into());
                }
                Err(e) => {
                    p.set_loader_error(e.into());
                    p.set_loader_state("error".into());
                }
            }
        },
    );
}

fn draw_loader_choices(_ui: &AppWindow, list: &[(String, bool)], installed: Option<&str>) {
    let rows: Vec<LoaderChoice> = list
        .iter()
        .map(|(v, stable)| {
            let mut label = v.clone();
            if *stable {
                label += " · stable";
            }
            if Some(v.as_str()) == installed {
                label += " · installed";
            }
            LoaderChoice { version: v.into(), label: label.into() }
        })
        .collect();
    models().loaders.set_vec(rows);
}

fn install_loader(app: &Arc<App>, ui: &AppWindow) {
    let p = InstPage::get(ui);
    let Some(choice) = models().loaders.row_data(p.get_loader_pick().max(0) as usize) else { return };
    let (id, gen) = current();
    let Some(instance) = page(|pg| pg.instance.clone()) else { return };
    let version = choice.version.to_string();
    let force = instance.loader_version.as_deref() == Some(version.as_str());
    let label = format!("{} {version}", loader_label(instance.loader.as_str()));
    p.set_loader_installing(true);
    let app2 = app.clone();
    app.spawn(
        async move { inst::instance_install_loader_with(&app2.host, &app2.state, id, Some(version), Some(force)).await.map_err(ctx::err) },
        {
            move |ui, r| {
                let p = InstPage::get(ui);
                p.set_loader_installing(false);
                ctx::progress(ui, "", -1.0);
                match r {
                    Ok(updated) => {
                        ctx::toast(ui, "success", &format!("Installed {label}"), "Your mods stay where they are.");
                        lobby::refresh();
                        if still(gen) {
                            let instance = page(|pg| {
                                if let Some(i) = pg.instance.as_mut() {
                                    i.loader_version = updated.loader_version.clone();
                                }
                                pg.instance.clone()
                            });
                            if let Some(i) = instance {
                                draw_header(ui, &i);
                                p.set_loader_installed(i.loader_version.clone().unwrap_or_default().into());
                                let list: Vec<(String, bool)> = models().loaders.iter().map(|c| (c.version.to_string(), c.label.contains("stable"))).collect();
                                draw_loader_choices(ui, &list, i.loader_version.as_deref());
                            }
                        }
                    }
                    Err(e) => {
                        ctx::toast(ui, "error", &format!("Couldn't install {label}"), &e);
                    }
                }
            }
        },
    );
}

// ---------- header actions ----------

fn rename(app: &Arc<App>, ui: &AppWindow, name: String) {
    let name = name.trim().to_string();
    let (id, gen) = current();
    if name.is_empty() || page(|pg| pg.instance.as_ref().map(|i| i.name == name).unwrap_or(true)) {
        return;
    }
    let p = InstPage::get(ui);
    p.set_working(true);
    p.set_name(name.clone().into());
    let app2 = app.clone();
    let old = id.clone();
    app.spawn(async move { inst::instance_rename_with(&app2.state, id, name).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            let p = InstPage::get(ui);
            p.set_working(false);
            match r {
                Ok(updated) => {
                    if updated.id != old {
                        // The folder followed the name: the instance has a new id.
                        CONSOLE.with(|c| {
                            let mut c = c.borrow_mut();
                            if let Some(q) = c.remove(&old) {
                                c.insert(updated.id.clone(), q);
                            }
                        });
                        if lobby::selected().map(|r| r.id) == Some(old.clone()) {
                            lobby::select_id(&app, &updated.id);
                        }
                        if still(gen) {
                            page(|pg| pg.id = updated.id.clone());
                            Nav::get(ui).set_instance_id(updated.id.clone().into());
                        }
                    }
                    if still(gen) {
                        page(|pg| {
                            if let Some(i) = pg.instance.as_mut() {
                                i.id = updated.id.clone();
                                i.name = updated.name.clone();
                            }
                        });
                        draw_header(ui, &updated);
                    }
                    lobby::refresh();
                    ctx::toast(ui, "success", &format!("Renamed to {}", updated.name), "");
                }
                Err(e) => {
                    if let Some(i) = page(|pg| pg.instance.clone()) {
                        p.set_name(i.name.into());
                    }
                    ctx::toast(ui, "error", "Couldn't rename the instance", &e);
                }
            }
        }
    });
}

fn duplicate(app: &Arc<App>, ui: &AppWindow) {
    let (id, _) = current();
    let p = InstPage::get(ui);
    p.set_working(true);
    ctx::progress(ui, "Duplicating instance", -1.0);
    let app2 = app.clone();
    app.spawn(async move { inst::instance_duplicate_with(&app2.state, id, None).await.map_err(ctx::err) }, move |ui, r| {
        InstPage::get(ui).set_working(false);
        ctx::progress(ui, "", -1.0);
        match r {
            Ok(copy) => {
                ctx::toast(ui, "success", &format!("Duplicated as {}", copy.name), "You're looking at the copy now.");
                lobby::refresh();
                Nav::get(ui).invoke_open_instance(copy.id.into());
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't duplicate the instance", &e);
            }
        }
    });
}

fn export(app: &Arc<App>, ui: &AppWindow) {
    let (id, _) = current();
    let name = page(|pg| pg.instance.as_ref().map(|i| i.name.clone())).unwrap_or_default();
    let Some(dialog) = with_parent(
        ui,
        rfd::AsyncFileDialog::new().set_title("Export as a modpack").set_file_name(format!("{name}.mrpack")).add_filter("Modrinth modpack", &["mrpack"]),
    ) else {
        return;
    };
    let app2 = app.clone();
    let weak = app.weak.clone();
    app.spawn(
        async move {
            let target = dialog.save_file().await?;
            let mut path = target.path().to_path_buf();
            if path.extension().is_none() {
                path.set_extension("mrpack");
            }
            let _ = weak.upgrade_in_event_loop(|ui| {
                InstPage::get(&ui).set_working(true);
                ctx::progress(&ui, "Exporting modpack", -1.0);
            });
            Some(inst::modpack_export_with(&app2.state, id, path.to_string_lossy().to_string()).await.map_err(ctx::err))
        },
        |ui, r| {
            InstPage::get(ui).set_working(false);
            ctx::progress(ui, "", -1.0);
            match r {
                Some(Ok(path)) => {
                    ctx::toast(ui, "success", "Modpack exported", &path);
                }
                Some(Err(e)) => {
                    ctx::toast(ui, "error", "Couldn't export the modpack", &e);
                }
                None => {}
            }
        },
    );
}

fn delete_instance(app: &Arc<App>, ui: &AppWindow, files: bool) {
    let (id, _) = current();
    let name = page(|pg| pg.instance.as_ref().map(|i| i.name.clone())).unwrap_or_default();
    if InstPage::get(ui).get_running() {
        ctx::toast(ui, "info", "Stop the game first", "Close Minecraft before deleting this instance.");
        return;
    }
    InstPage::get(ui).set_working(true);
    page(|pg| pg.save_timer = None);
    let app2 = app.clone();
    let id2 = id.clone();
    app.spawn(async move { inst::instance_delete_with(&app2.state, id2, files).await.map_err(ctx::err) }, {
        let app = app.clone();
        move |ui, r| {
            InstPage::get(ui).set_working(false);
            match r {
                Ok(()) => {
                    CONSOLE.with(|c| c.borrow_mut().remove(&id));
                    page(|pg| {
                        pg.gen += 1;
                        pg.id.clear();
                        pg.instance = None;
                    });
                    ctx::toast(ui, "success", &format!("Deleted {name}"), "");
                    lobby::refresh();
                    back(&app, ui);
                }
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't delete the instance", &e);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------

thread_local! {
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
}

fn app2_weak_app() -> Option<Arc<App>> {
    APP.with(|a| a.borrow().clone())
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    let m = Rc::new(Models {
        content: Rc::new(VecModel::default()),
        worlds: Rc::new(VecModel::default()),
        backups: Rc::new(VecModel::default()),
        servers: Rc::new(VecModel::default()),
        shots: Rc::new(VecModel::default()),
        log: Rc::new(VecModel::default()),
        scan: Rc::new(VecModel::default()),
        loaders: Rc::new(VecModel::default()),
    });
    let p = InstPage::get(ui);
    p.set_content(ModelRc::from(m.content.clone()));
    p.set_worlds(ModelRc::from(m.worlds.clone()));
    p.set_backups(ModelRc::from(m.backups.clone()));
    p.set_servers(ModelRc::from(m.servers.clone()));
    p.set_shots(ModelRc::from(m.shots.clone()));
    p.set_log(ModelRc::from(m.log.clone()));
    p.set_scan_rows(ModelRc::from(m.scan.clone()));
    p.set_loader_versions(ModelRc::from(m.loaders.clone()));
    MODELS.with(|x| *x.borrow_mut() = Some(m));

    {
        let app = app.clone();
        ctx::on_page(move |ui, page_name| {
            if page_name == "instance" {
                open(&app, ui);
            } else {
                flush_save(&app);
                InstPage::get(ui).set_viewer(-1);
            }
        });
    }
    {
        let app = app.clone();
        ctx::on_event(move |ui, event, payload| match event {
            "game://output" => on_game_output(ui, payload),
            "game://exit" => {
                let exited = payload.get("instanceId").and_then(|v| v.as_str()).unwrap_or("");
                let (id, _) = current();
                if exited != id || Nav::get(ui).get_page() != "instance" {
                    return;
                }
                update_running(&app, ui);
                // Play time, last played, worlds and the server list may all have changed.
                if let Ok(instance) = app.block(inst::instance_get_with(&app.state, id)) {
                    page(|pg| {
                        if let Some(i) = pg.instance.as_mut() {
                            i.play_time_secs = instance.play_time_secs;
                            i.last_played = instance.last_played.clone();
                        }
                    });
                    draw_header(ui, &instance);
                }
                let (worlds, servers, shots) = page(|pg| (pg.loaded[TAB_WORLDS as usize], pg.loaded[TAB_SERVERS as usize] && pg.saved == pg.draft, pg.loaded[TAB_SHOTS as usize]));
                if worlds {
                    load_worlds(&app, ui, true);
                }
                if servers {
                    load_servers(&app, ui, true);
                }
                if shots {
                    load_shots(&app, ui, true);
                }
            }
            _ => {}
        });
    }

    // Play / Stop stay honest while the page shows.
    {
        let app = app.clone();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1200), move || {
            if let Some(ui) = app.weak.upgrade() {
                if Nav::get(&ui).get_page() == "instance" && InstPage::get(&ui).get_state() == "ready" {
                    update_running(&app, &ui);
                }
            }
        });
        std::mem::forget(timer);
    }

    macro_rules! on {
        ($name:ident, |$app:ident, $ui:ident $(, $arg:ident)*| $body:expr) => {{
            let $app = app.clone();
            p.$name(move |$($arg),*| {
                let Some($ui) = $app.weak.upgrade() else { return Default::default() };
                let $ui = &$ui;
                $body
            });
        }};
    }

    on!(on_back, |app, ui| back(&app, ui));
    on!(on_retry, |app, ui| open(&app, ui));
    on!(on_tab_changed, |app, ui, tab| load_tab(&app, ui, tab, false));
    on!(on_play, |app, ui| {
        let (id, _) = current();
        lobby::play_id(&app, &id);
        update_running(&app, ui);
    });
    on!(on_stop, |app, ui| {
        let (id, _) = current();
        let app2 = app.clone();
        let app3 = app.clone();
        app.spawn(async move { launch::stop_with(&app2.state, id).await.map_err(ctx::err) }, move |ui, r| {
            if let Err(e) = r {
                ctx::toast(ui, "error", "Couldn't stop the game", &e);
            }
            lobby::refresh();
            update_running(&app3, ui);
        });
        let _ = ui;
    });
    on!(on_open_folder, |app, ui| {
        let _ = ui;
        if let Some(i) = page(|pg| pg.instance.clone()) {
            reveal(&app, game_dir(&app.state.paths, &i).to_string_lossy().to_string());
        }
    });
    on!(on_rename, |app, ui, name| rename(&app, ui, name.to_string()));
    on!(on_pick_icon, |app, ui| save_icon(&app, ui, true));
    on!(on_clear_icon, |app, ui| save_icon(&app, ui, false));
    on!(on_duplicate, |app, ui| duplicate(&app, ui));
    on!(on_export, |app, ui| export(&app, ui));
    on!(on_delete, |app, ui, files| delete_instance(&app, ui, files));
    on!(on_scan, |app, ui| run_scan(&app, ui));

    // content
    on!(on_content_search, |app, ui, text| {
        let _ = &app;
        page(|pg| pg.query = text.to_string());
        draw_content(ui);
    });
    on!(on_content_filter_changed, |app, ui, _i| {
        let _ = &app;
        draw_content(ui);
    });
    on!(on_toggle_content, |app, ui, path, enabled| toggle_content(&app, ui, path.to_string(), enabled));
    on!(on_delete_content, |app, ui, path| delete_content(&app, ui, path.to_string()));
    on!(on_add_content, |app, ui| add_content(&app, ui));
    on!(on_add_files, |app, ui| add_files(&app, ui));
    on!(on_refresh_content, |app, ui| load_content(&app, ui, false));

    // worlds
    on!(on_play_world, |app, ui, world| launch_into(&app, ui, QuickPlay::Singleplayer { world: world.to_string() }));
    on!(on_backup_world, |app, ui, world| backup_world(&app, ui, world.to_string()));
    on!(on_restore_backup, |app, ui, file| restore_backup(&app, ui, file.to_string()));
    on!(on_delete_backup, |app, ui, file| delete_backup(&app, ui, file.to_string()));
    on!(on_reveal_world, |app, ui, world| {
        let _ = ui;
        if let Some(path) = page(|pg| pg.worlds.as_ref().and_then(|o| o.worlds.iter().find(|w| w.name == world.as_str()).map(|w| w.path.clone()))) {
            reveal(&app, path);
        }
    });
    on!(on_open_saves, |app, ui| {
        let _ = ui;
        if let Some(path) = page(|pg| pg.worlds.as_ref().map(|o| o.saves_path.clone())) {
            reveal(&app, path);
        }
    });
    on!(on_open_backups, |app, ui| {
        let _ = ui;
        if let Some(path) = page(|pg| pg.worlds.as_ref().map(|o| o.backups_path.clone())) {
            reveal(&app, path);
        }
    });
    on!(on_refresh_worlds, |app, ui| load_worlds(&app, ui, false));

    // servers
    on!(on_server_apply, |app, ui, index, name, address, hidden, textures| {
        let _ = &app;
        SharedString::from(server_apply(ui, index, &name, &address, hidden, textures))
    });
    on!(on_server_join, |app, ui, index| {
        if let Some(address) = page(|pg| pg.draft.get(index as usize).map(|s| s.address.clone())) {
            launch_into(&app, ui, QuickPlay::Multiplayer { address });
        }
    });
    on!(on_server_move, |app, ui, index, by| {
        let _ = &app;
        page(|pg| {
            let from = index as usize;
            let to = index + by;
            if to >= 0 && (to as usize) < pg.draft.len() && from < pg.draft.len() {
                let entry = pg.draft.remove(from);
                pg.draft.insert(to as usize, entry);
            }
        });
        draw_servers(ui);
    });
    on!(on_server_remove, |app, ui, index| {
        let _ = &app;
        page(|pg| {
            if (index as usize) < pg.draft.len() {
                pg.draft.remove(index as usize);
            }
        });
        draw_servers(ui);
    });
    on!(on_servers_save, |app, ui| save_servers(&app, ui));
    on!(on_servers_revert, |app, ui| {
        let _ = &app;
        page(|pg| pg.draft = pg.saved.clone());
        draw_servers(ui);
    });
    on!(on_open_servers_folder, |app, ui| {
        let _ = ui;
        if let Some(i) = page(|pg| pg.instance.clone()) {
            reveal(&app, game_dir(&app.state.paths, &i).to_string_lossy().to_string());
        }
    });
    on!(on_refresh_servers, |app, ui| load_servers(&app, ui, false));

    // screenshots
    on!(on_open_shot, |app, ui, index| open_shot(&app, ui, index));
    on!(on_delete_shot, |app, ui, name| delete_shot(&app, ui, name.to_string()));
    on!(on_reveal_shot, |app, ui, name| {
        let _ = ui;
        if let Some(path) = page(|pg| pg.shots.iter().find(|s| s.name == name.as_str()).map(|s| s.path.clone())) {
            reveal(&app, path);
        }
    });
    on!(on_open_shots_folder, |app, ui| {
        match page(|pg| (!pg.shots_dir.is_empty()).then(|| pg.shots_dir.clone())) {
            Some(dir) => reveal(&app, dir),
            None => {
                ctx::toast(ui, "info", "No screenshots folder yet", "The game makes it the first time you press F2.");
            }
        }
    });
    on!(on_refresh_shots, |app, ui| load_shots(&app, ui, false));

    // logs
    on!(on_load_log, |app, ui| load_log(&app, ui, false));
    on!(on_copy_log, |app, ui| {
        let _ = &app;
        copy_log(ui);
    });
    on!(on_clear_log, |app, ui| {
        let _ = &app;
        let (id, _) = current();
        CONSOLE.with(|c| c.borrow_mut().remove(&id));
        show_console(ui);
    });
    on!(on_open_logs, |app, ui| {
        let _ = ui;
        let (id, _) = current();
        let dir = app.state.paths.instance_dir(&id).join("logs");
        if dir.is_dir() {
            reveal(&app, dir.to_string_lossy().to_string());
        } else {
            ctx::toast(ui, "info", "No logs yet", "The game makes its logs folder the first time it runs.");
        }
    });

    // settings
    on!(on_settings_changed, |app, ui| settings_changed(&app, ui));
    on!(on_mem_moved, |app, ui, max_moved| {
        let p = InstPage::get(ui);
        if max_moved && p.get_mem_max() < p.get_mem_min() {
            p.set_mem_min(p.get_mem_max());
        } else if !max_moved && p.get_mem_min() > p.get_mem_max() {
            p.set_mem_max(p.get_mem_min());
        }
        settings_changed(&app, ui);
    });
    on!(on_browse_java, |app, ui| {
        let Some(dialog) = with_parent(ui, rfd::AsyncFileDialog::new().set_title("Choose a Java program (java.exe or javaw.exe)").add_filter("Java", &["exe"])) else { return };
        let app2 = app.clone();
        app.spawn(async move { dialog.pick_file().await.map(|f| f.path().to_string_lossy().to_string()) }, move |ui, path| {
            if let Some(path) = path {
                InstPage::get(ui).set_java_path(path.into());
                settings_changed(&app2, ui);
            }
        });
    });
    on!(on_load_loader_versions, |app, ui| load_loader_versions(&app, ui));
    on!(on_install_loader, |app, ui| install_loader(&app, ui));
}

// ---------------------------------------------------------------------------
// The Windows clipboard (Copy in Logs)

mod clipboard {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 2;

    /// Put text on the clipboard. False if another program holds it.
    pub fn set(text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            EmptyClipboard();
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            let mut ok = false;
            if !mem.is_null() {
                let dst = GlobalLock(mem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    GlobalUnlock(mem);
                    ok = !SetClipboardData(CF_UNICODETEXT, mem).is_null();
                }
                if !ok {
                    GlobalFree(mem);
                }
            }
            CloseClipboard();
            ok
        }
    }
}
