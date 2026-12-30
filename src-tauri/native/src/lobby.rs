//! The Play page: instances, the version switcher, Play/Stop and the advent calendar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::commands::{instance as inst, launch, social};
use slint::{ComponentHandle, Global, Image, Model, ModelRc, VecModel};

use crate::ctx::{self, ago, image_of, loader_label, App};
use crate::pictures::{self, Source};
use crate::{AppWindow, Create, Door, Inst, Lobby, VerItem, WorldItem};

pub const ORBIT_ID: &str = "__orbit-client";

/// One row of the instance list as the UI shows it.
#[derive(Clone)]
pub struct InstRow {
    pub id: String,
    pub name: String,
    pub version: String,
    pub loader: String,
    pub sub: String,
    pub running: bool,
    pub placeholder: bool,
    pub pictures: Source,
}

static SELECTED: Mutex<Option<String>> = Mutex::new(None);
static ROWS: Mutex<Vec<InstRow>> = Mutex::new(Vec::new());
static LAUNCHING: Mutex<bool> = Mutex::new(false);

thread_local! {
    static REDRAW: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    static REPAINT: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    static ADVENT: RefCell<Option<Rc<dyn Fn(Option<serde_json::Value>, Option<String>)>>> = const { RefCell::new(None) };
}

/// Re-read instances and redraw the Play page. Call after creating, renaming or deleting one.
pub fn refresh() {
    REDRAW.with(|r| {
        if let Some(f) = r.borrow().clone() {
            f();
        }
    });
}

/// The instance selected on the Play page (the first one if none is).
pub fn selected() -> Option<InstRow> {
    let rows = ROWS.lock().unwrap();
    let id = SELECTED.lock().unwrap().clone();
    id.and_then(|id| rows.iter().find(|r| r.id == id).cloned()).or_else(|| rows.first().cloned())
}

/// Select an instance by id (e.g. right after creating it).
pub fn select_id(app: &App, id: &str) {
    *SELECTED.lock().unwrap() = Some(id.to_string());
    // Keep whatever else other areas saved in the same file.
    let path = prefs_path(app);
    let mut prefs = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    prefs["selected"] = serde_json::Value::String(id.to_string());
    let _ = std::fs::write(path, prefs.to_string());
    refresh();
}

/// Start an instance by id from anywhere (the instance page's Play button, a friend's Join).
pub fn play_id(app: &Arc<App>, id: &str) {
    select_id(app, id);
    if let Some(ui) = app.weak.upgrade() {
        Lobby::get(&ui).invoke_play();
    }
}

fn prefs_path(app: &App) -> std::path::PathBuf {
    app.state.paths.root.join("native-ui.json")
}

async fn load_rows(state: &orbit_launcher_lib::state::AppState) -> Vec<InstRow> {
    let running: Vec<String> = launch::running_with(state).await;
    let mut list = inst::instance_list_with(state).await;
    list.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(a.name.cmp(&b.name)));
    let orbit = list.iter().position(|i| i.tags.iter().any(|t| t == "orbit-client"));
    let mut folders = HashMap::new();
    for i in &list {
        if let Ok(instance) = inst::instance_get_with(state, i.id.clone()).await {
            folders.insert(i.id.clone(), orbit_launcher_lib::core::instance::game_dir(&state.paths, &instance));
        }
    }
    let to_row = |i: &orbit_launcher_lib::core::launch::InstanceSummary| {
        let loader = loader_label(&i.loader);
        let mut sub = format!("{} {}", loader, i.game_version);
        if i.mod_count > 0 {
            sub += &format!(" · {} {}", i.mod_count, if i.mod_count == 1 { "mod" } else { "mods" });
        }
        if let Some(p) = &i.last_played {
            sub += &format!(" · played {}", ago(p));
        }
        InstRow {
            id: i.id.clone(),
            name: i.name.clone(),
            version: i.game_version.clone(),
            loader,
            sub,
            running: running.contains(&i.id),
            placeholder: false,
            pictures: Source::new(i.icon.clone(), &folders.get(&i.id).cloned().unwrap_or_default(), i.tags.iter().any(|t| t == "orbit-client")),
        }
    };
    let mut rows = Vec::new();
    match orbit {
        Some(index) => rows.push(to_row(&list.remove(index))),
        None => rows.push(InstRow {
            id: ORBIT_ID.into(),
            name: "Orbit Client".into(),
            version: "1.21.11".into(),
            loader: "Fabric".into(),
            sub: "Fabric 1.21.11 · not installed".into(),
            running: false,
            placeholder: true,
            pictures: Source { orbit: true, stamp: "orbit".into(), ..Default::default() },
        }),
    }
    rows.extend(list.iter().map(to_row));
    rows
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    *SELECTED.lock().unwrap() = std::fs::read_to_string(prefs_path(app))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("selected").and_then(|s| s.as_str()).map(String::from));

    let lobby = Lobby::get(ui);
    let instances_model = Rc::new(VecModel::<Inst>::default());
    lobby.set_instances(ModelRc::from(instances_model.clone()));
    let versions_model = Rc::new(VecModel::<VerItem>::default());
    lobby.set_versions(ModelRc::from(versions_model.clone()));
    // The pictures on screen, as pictures::changes() counts them.
    let shown = Rc::new(std::cell::Cell::new(0u64));

    // Reads instances on the runtime (disk), then draws on the UI thread. Overlapping refreshes
    // are skipped so a slow disk never queues work up.
    let busy = Rc::new(std::cell::Cell::new(false));
    let draw: Rc<dyn Fn(Vec<InstRow>)> = {
        let app = app.clone();
        Rc::new(move |rows: Vec<InstRow>| {
            let Some(ui) = app.weak.upgrade() else { return };
            let unchanged = {
                let old = ROWS.lock().unwrap();
                old.len() == rows.len()
                    && old.iter().zip(rows.iter()).all(|(a, b)| a.id == b.id && a.name == b.name && a.sub == b.sub && a.running == b.running)
            };
            *ROWS.lock().unwrap() = rows.clone();
            let selected = selected().map(|r| r.id).unwrap_or_default();
            let index = rows.iter().position(|r| r.id == selected).unwrap_or(0);
            for r in &rows {
                let id = r.id.clone();
                pictures::want(&app, &r.id, &r.pictures, move |ui| {
                    crate::instance_page::picture_changed(ui, &id);
                    REPAINT.with(|f| {
                        if let Some(f) = f.borrow().clone() {
                            f();
                        }
                    });
                });
            }
            let fresh = shown.replace(pictures::changes()) != pictures::changes();
            let items: Vec<Inst> = rows
                .iter()
                .map(|r| {
                    let p = pictures::get(&r.id);
                    Inst {
                        id: r.id.clone().into(),
                        name: r.name.clone().into(),
                        sub: r.sub.clone().into(),
                        version: r.version.clone().into(),
                        loader: format!("{} {}", r.loader, r.version).into(),
                        has_art: p.cover.is_some(),
                        art: p.cover.unwrap_or_default(),
                        has_icon: p.icon.is_some(),
                        icon: p.icon.unwrap_or_default(),
                        letter: r.pictures.letter(&r.name).into(),
                        running: r.running,
                        placeholder: r.placeholder,
                    }
                })
                .collect();
            if fresh || !unchanged || instances_model.row_count() == 0 {
                // same list: only touch the rows that changed, so hovering a card isn't interrupted
                let same = instances_model.row_count() == items.len() && instances_model.iter().zip(&items).all(|(a, b)| a.id == b.id);
                if same {
                    for (i, item) in items.into_iter().enumerate() {
                        if instances_model.row_data(i).as_ref() != Some(&item) {
                            instances_model.set_row_data(i, item);
                        }
                    }
                } else {
                    instances_model.set_vec(items);
                }
            }
            // One entry per loader + version, each pointing at the newest instance that plays it.
            let mut seen = Vec::new();
            let mut versions = Vec::new();
            for (i, r) in rows.iter().enumerate() {
                let key = format!("{} {}", r.loader, r.version);
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key.clone());
                versions.push(VerItem { label: key.into(), trail: r.name.clone().into(), index: i as i32 });
            }
            if !unchanged || versions_model.row_count() == 0 { versions_model.set_vec(versions); }
            let lobby = Lobby::get(&ui);
            lobby.set_selected(index as i32);
            lobby.set_loaded(true);
            if let Some(sel) = rows.get(index) {
                let launching = *LAUNCHING.lock().unwrap();
                lobby.set_play_state(
                    if sel.running { "stop" } else if launching { "starting" } else if sel.placeholder { "install" } else { "play" }.into(),
                );
            }
        })
    };
    // First draw happens before the window shows, so it reads synchronously.
    draw(app.block(load_rows(&app.state)));
    REPAINT.with(|r| {
        let draw = draw.clone();
        *r.borrow_mut() = Some(Rc::new(move || {
            let rows = ROWS.lock().unwrap().clone();
            draw(rows);
        }));
    });
    let redraw: Rc<dyn Fn()> = {
        let app = app.clone();
        Rc::new(move || {
            if busy.get() {
                return;
            }
            busy.set(true);
            let state = app.state.clone();
            let draw = draw.clone();
            let busy = busy.clone();
            app.spawn(async move { load_rows(&state).await }, move |_, rows| {
                busy.set(false);
                draw(rows);
            });
        })
    };
    REDRAW.with(|r| *r.borrow_mut() = Some(redraw.clone()));

    {
        let app = app.clone();
        lobby.on_select(move |i| {
            let id = ROWS.lock().unwrap().get(i as usize).map(|r| r.id.clone());
            if let Some(id) = id {
                select_id(&app, &id);
            }
        });
    }

    // Play: Orbit Client installs itself first if it isn't there yet.
    {
        let app = app.clone();
        lobby.on_play(move || {
            let Some(selected) = selected() else { return };
            if selected.running || *LAUNCHING.lock().unwrap() {
                return;
            }
            *LAUNCHING.lock().unwrap() = true;
            refresh();
            let app2 = app.clone();
            app.spawn(
                async move {
                    let mut id = selected.id.clone();
                    if selected.placeholder {
                        id = orbit_launcher_lib::commands::orbit::orbit_client_install_with(&app2.host, &app2.state).await.map_err(ctx::err)?.id;
                    }
                    launch::launch_with(&app2.host, &app2.state, id.clone(), None).await.map_err(ctx::err)?;
                    Ok::<String, String>(id)
                },
                move |ui, result| {
                    *LAUNCHING.lock().unwrap() = false;
                    match result {
                        Ok(id) => *SELECTED.lock().unwrap() = Some(id),
                        Err(e) => {
                            ctx::toast(ui, "error", "Couldn't start the game", &e);
                        }
                    }
                    ctx::progress(ui, "", -1.0);
                    refresh();
                },
            );
        });
    }
    {
        let app = app.clone();
        lobby.on_stop(move || {
            let Some(selected) = selected() else { return };
            let app2 = app.clone();
            app.spawn(async move { launch::stop_with(&app2.state, selected.id).await }, |ui, result| {
                if let Err(e) = result {
                    ctx::toast(ui, "error", "Couldn't stop the game", &ctx::err(e));
                }
                refresh();
            });
        });
    }
    {
        let app = app.clone();
        lobby.on_open_folder(move || {
            let Some(selected) = selected() else { return };
            if selected.placeholder {
                return;
            }
            if let Ok(instance) = app.block(inst::instance_get_with(&app.state, selected.id)) {
                let dir = orbit_launcher_lib::core::instance::game_dir(&app.state.paths, &instance);
                let _ = std::process::Command::new("explorer").arg(dir).spawn();
            }
        });
    }
    {
        let weak = ui.as_weak();
        lobby.on_new_instance(move || {
            if let Some(ui) = weak.upgrade() {
                Create::get(&ui).invoke_new_instance();
            }
        });
        let weak = ui.as_weak();
        lobby.on_import(move || {
            if let Some(ui) = weak.upgrade() {
                Create::get(&ui).invoke_import();
            }
        });
    }

    init_advent(app, ui);
    init_worlds(app, ui);

    // Running games change on their own: keep Play/Stop honest.
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3), refresh);
    std::mem::forget(timer);
}

// ---------- your worlds (under Your instances) ----------

/// A world from any instance, newest first.
struct WorldRow {
    inst: String,
    inst_name: String,
    name: String,
    played: Option<chrono::DateTime<chrono::Utc>>,
    icon: Option<image::RgbaImage>,
}

/// Every instance's worlds and their folders, most recently played first. Only reads each world's
/// level.dat date (not its size), so it stays quick with big worlds.
async fn find_worlds(state: &orbit_launcher_lib::state::AppState) -> Vec<(WorldRow, std::path::PathBuf)> {
    let mut out: Vec<(WorldRow, std::path::PathBuf)> = Vec::new();
    for summary in inst::instance_list_with(state).await {
        let Ok(instance) = inst::instance_get_with(state, summary.id.clone()).await else { continue };
        let saves = orbit_launcher_lib::core::instance::game_dir(&state.paths, &instance).join("saves");
        let Ok(entries) = std::fs::read_dir(&saves) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(path.join("level.dat")) else { continue };
            out.push((
                WorldRow {
                    inst: summary.id.clone(),
                    inst_name: summary.name.clone(),
                    name: entry.file_name().to_string_lossy().to_string(),
                    played: meta.modified().ok().map(chrono::DateTime::<chrono::Utc>::from),
                    icon: None,
                },
                path,
            ));
        }
    }
    out.sort_by(|a, b| b.0.played.cmp(&a.0.played));
    // the row shows the newest 12; "View all" shows the rest
    out.truncate(300);
    out
}

/// (world, instance, folder)
pub async fn worlds_of_mine(state: &orbit_launcher_lib::state::AppState) -> Vec<(String, String, std::path::PathBuf)> {
    find_worlds(state).await.into_iter().map(|(w, dir)| (w.name, w.inst_name, dir)).collect()
}

async fn load_worlds(state: &orbit_launcher_lib::state::AppState) -> Vec<WorldRow> {
    find_worlds(state)
        .await
        .into_iter()
        .map(|(mut row, path)| {
            row.icon = image::open(path.join("icon.png")).ok().map(|i| i.to_rgba8());
            row
        })
        .collect()
}

fn init_worlds(app: &Arc<App>, ui: &AppWindow) {
    let lobby = Lobby::get(ui);
    {
        let app = app.clone();
        lobby.on_load_worlds(move || {
            let app2 = app.clone();
            app.spawn(async move { load_worlds(&app2.state).await }, |ui, rows| {
                let items: Vec<WorldItem> = rows
                    .into_iter()
                    .map(|w| {
                        let when = w.played.map(|t| ago(&t.to_rfc3339())).unwrap_or_default();
                        WorldItem {
                            inst_id: w.inst.into(),
                            name: w.name.into(),
                            sub: if when.is_empty() { w.inst_name } else { format!("{} · {}", w.inst_name, when) }.into(),
                            has_icon: w.icon.is_some(),
                            icon: w.icon.as_ref().map(image_of).unwrap_or_default(),
                        }
                    })
                    .collect();
                let lobby = Lobby::get(ui);
                lobby.set_worlds(ModelRc::new(VecModel::from(items)));
                lobby.set_worlds_loaded(true);
            });
        });
    }
    // Join: start that instance straight into the world.
    {
        let app = app.clone();
        lobby.on_join_world(move |inst_id, world| {
            let inst_id = inst_id.to_string();
            let world = world.to_string();
            if *LAUNCHING.lock().unwrap() {
                return;
            }
            let running = ROWS.lock().unwrap().iter().any(|r| r.id == inst_id && r.running);
            if running {
                if let Some(ui) = app.weak.upgrade() {
                    ctx::toast(&ui, "info", "That instance is already playing", "Close the game first, then join the world.");
                }
                return;
            }
            select_id(&app, &inst_id);
            *LAUNCHING.lock().unwrap() = true;
            refresh();
            let app2 = app.clone();
            let quick = orbit_launcher_lib::core::instance::QuickPlay::Singleplayer { world };
            app.spawn(
                async move { launch::launch_with(&app2.host, &app2.state, inst_id, Some(quick)).await.map(|_| ()).map_err(ctx::err) },
                |ui, result| {
                    *LAUNCHING.lock().unwrap() = false;
                    if let Err(e) = result {
                        ctx::toast(ui, "error", "Couldn't start the game", &e);
                    }
                    ctx::progress(ui, "", -1.0);
                    refresh();
                },
            );
        });
    }
    lobby.invoke_load_worlds();
}

// ---------- advent calendar ----------

const ADVENT_IDS: [&str; 24] = [
    "xmas_santa_hat", "xmas_candy_cane", "xmas_snowflake_halo", "xmas_gingerbread", "xmas_reindeer_nose", "xmas_holly_crown",
    "xmas_gift_pack", "xmas_wreath", "xmas_tree_topper", "xmas_snowman", "xmas_snow_goggles", "xmas_stocking",
    "xmas_bauble", "xmas_antlers", "xmas_peppermints", "xmas_ice_crown", "xmas_frost_wings", "xmas_festive_cape",
    "xmas_north_star", "xmas_scarf", "xmas_cookies", "xmas_elf_hat", "xmas_snow_globe", "xmas_star_aura",
];

macro_rules! sprites {
    ($($id:literal),*) => { [$(include_bytes!(concat!("../../../src/assets/festive/advent/", $id, ".png")).as_slice()),*] };
}
static SPRITES: [&[u8]; 24] = sprites!(
    "xmas_santa_hat", "xmas_candy_cane", "xmas_snowflake_halo", "xmas_gingerbread", "xmas_reindeer_nose", "xmas_holly_crown",
    "xmas_gift_pack", "xmas_wreath", "xmas_tree_topper", "xmas_snowman", "xmas_snow_goggles", "xmas_stocking",
    "xmas_bauble", "xmas_antlers", "xmas_peppermints", "xmas_ice_crown", "xmas_frost_wings", "xmas_festive_cape",
    "xmas_north_star", "xmas_scarf", "xmas_cookies", "xmas_elf_hat", "xmas_snow_globe", "xmas_star_aura"
);

/// "xmas_santa_hat" -> "Santa Hat".
fn cosmetic_name(id: &str) -> String {
    id.trim_start_matches("xmas_")
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn apply_advent(result: Result<serde_json::Value, String>) {
    ADVENT.with(|f| {
        if let Some(f) = f.borrow().clone() {
            match result {
                Ok(v) => f(Some(v), None),
                Err(e) => f(None, Some(e)),
            }
        }
    });
}

fn init_advent(app: &Arc<App>, ui: &AppWindow) {
    let december = chrono::Local::now().format("%m").to_string() == "12";
    let lobby = Lobby::get(ui);
    lobby.set_advent_season(december);
    if !december {
        return;
    }
    let doors_model = Rc::new(VecModel::<Door>::default());
    lobby.set_doors(ModelRc::from(doors_model.clone()));
    let sprites: Rc<Vec<Image>> = Rc::new(SPRITES.iter().map(|b| image_of(&ctx::decode(b))).collect());
    let weak = ui.as_weak();
    let apply: Rc<dyn Fn(Option<serde_json::Value>, Option<String>)> = Rc::new(move |status, error| {
        let Some(ui) = weak.upgrade() else { return };
        let lobby = Lobby::get(&ui);
        lobby.set_advent_busy(false);
        let list = |key: &str| -> Vec<u64> {
            status.as_ref().and_then(|s| s.get(key)).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|d| d.as_u64()).collect()).unwrap_or_default()
        };
        let claimed = list("claimed");
        let open = list("open");
        let today = chrono::Local::now().format("%d").to_string().parse::<u64>().unwrap_or(0);
        let doors: Vec<Door> = (1..=24u64)
            .map(|day| Door {
                day: day as i32,
                state: if claimed.contains(&day) { "claimed" } else if open.contains(&day) { "today" } else if day < today { "missed" } else { "locked" }.into(),
                sprite: sprites[(day - 1) as usize].clone(),
                name: cosmetic_name(ADVENT_IDS[(day - 1) as usize]).into(),
            })
            .collect();
        let openable: Vec<String> = open.iter().filter(|d| !claimed.contains(d)).map(|d| d.to_string()).collect();
        lobby.set_advent_claimed(claimed.len() as i32);
        lobby.set_advent_line(
            match error {
                Some(e) if e.to_lowercase().contains("sign in") || e.to_lowercase().contains("no account") => {
                    "Sign in to open the doors. Each one holds a cosmetic for Orbit Client.".into()
                }
                Some(_) => "Can't reach the calendar right now. Try again in a minute.".into(),
                None if !openable.is_empty() => format!("Door {} is open. Click it to unwrap today's cosmetic.", openable.join(" and ")),
                None => "A limited-edition cosmetic every day until Christmas. Come back tomorrow.".into(),
            }
            .into(),
        );
        doors_model.set_vec(doors);
    });
    ADVENT.with(|f| *f.borrow_mut() = Some(apply));
    let load = {
        let app = app.clone();
        move || {
            let app2 = app.clone();
            app.spawn(async move { social::advent_status_with(&app2.state).await.map_err(ctx::err) }, |_, r| apply_advent(r));
        }
    };
    load();
    lobby.on_advent_opened(load);
    let app = app.clone();
    lobby.on_claim(move |day| {
        let Some(ui) = app.weak.upgrade() else { return };
        Lobby::get(&ui).set_advent_busy(true);
        let app2 = app.clone();
        app.spawn(async move { social::advent_claim_with(&app2.state, day as u8).await.map_err(ctx::err) }, move |ui, r| {
            if r.is_ok() {
                let name = cosmetic_name(ADVENT_IDS[(day as usize).saturating_sub(1).min(23)]);
                ctx::toast(ui, "success", &format!("You unwrapped the {name}"), "It's in your cosmetics now. Wear it from Orbit Client.");
            }
            apply_advent(r);
        });
    });
}
