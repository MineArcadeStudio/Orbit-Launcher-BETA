//! Settings: every launcher setting, saved the moment it changes (a toast only when saving fails),
//! plus Java runtimes, game settings sync, folders, logs, appearance and the skin changer.
//! Appearance (reduce motion / transparency, and which graphics the launcher draws with) is the native
//! app's own and lives in `native-settings.json`.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use orbit_launcher_lib::commands::{instance as inst, java, skin, system};
use orbit_launcher_lib::core::config::Settings;
use orbit_launcher_lib::core::skin::SkinVariant;
use slint::{ComponentHandle, Global, Image, ModelRc, SharedString, VecModel};

use crate::ctx::{self, App};
use crate::friends::voice::{self, VoicePrefs};
use crate::{AppWindow, FolderRow, JavaRow, PickItem, PoolRow, Prefs, Theme};

const JAVA_MAJORS: [u32; 5] = [8, 16, 17, 21, 25];

thread_local! {
    /// What the voice chat lists show.
    static DEVICES: RefCell<voice::Devices> = RefCell::new(voice::Devices::default());
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
    /// Text fields save a moment after the last key, not on every key.
    static TEXT_TIMER: slint::Timer = slint::Timer::default();
    static JAVA_LOADED: Cell<bool> = const { Cell::new(false) };
    /// The skin file picked for upload.
    static SKIN_FILE: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The graphics this run started with: true the card (what the drivers were asked for at start-up).
    static GPU_RUNNING: Cell<bool> = const { Cell::new(true) };
}

fn the_app() -> Option<Arc<App>> {
    APP.with(|a| a.borrow().clone())
}

// ---------- the native app's own preferences ----------

#[derive(Default, Clone, Copy)]
struct NativePrefs {
    reduce_motion: bool,
    reduce_transparency: bool,
    square_corners: bool,
    /// Some(true) the graphics card, Some(false) the built-in graphics, None not chosen (the card).
    gpu: Option<bool>,
}

fn native_prefs_path(app: &App) -> std::path::PathBuf {
    app.state.paths.root.join("native-settings.json")
}

fn native_json(app: &App) -> serde_json::Value {
    std::fs::read(native_prefs_path(app))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

/// Settings > Voice chat.
pub fn voice_prefs(app: &App) -> VoicePrefs {
    let json = native_json(app);
    let device = |k: &str| json["voice"][k].as_str().map(str::to_string);
    VoicePrefs { input: device("input"), output: device("output"), noise: json["voice"]["noise"].as_bool().unwrap_or(true) }
}

fn change_voice(ui: &AppWindow, app: &App, edit: impl FnOnce(&mut VoicePrefs)) {
    let mut prefs = voice_prefs(app);
    edit(&mut prefs);
    let mut json = native_json(app);
    json["voice"] = serde_json::json!({ "input": prefs.input, "output": prefs.output, "noise": prefs.noise });
    if let Err(e) = std::fs::write(native_prefs_path(app), serde_json::to_vec_pretty(&json).unwrap_or_default()) {
        ctx::toast(ui, "error", "Couldn't save that setting", &ctx::err(e));
    }
    crate::friends::party::set_voice_prefs(prefs);
}

/// The microphones and speakers plugged in right now, with the chosen ones picked.
fn load_voice(app: &Arc<App>) {
    app.spawn(async { tokio::task::spawn_blocking(voice::devices).await.unwrap_or_default() }, |ui, found| {
        let Some(app) = the_app() else { return };
        let prefs = voice_prefs(&app);
        let p = Prefs::get(ui);
        // Row 0 is Windows' default; a chosen device that isn't plugged in gets a row of its own at the end.
        let rows = |list: &[(String, String)], default: &str, chosen: &Option<String>| {
            let mut names = vec![if default.is_empty() { "Default".to_string() } else { format!("Default ({default})") }];
            names.extend(list.iter().map(|(_, name)| name.clone()));
            let at = match chosen {
                None => 0,
                Some(id) => list.iter().position(|(i, _)| i == id).map(|i| i + 1).unwrap_or_else(|| {
                    names.push("Not plugged in (using the default)".into());
                    names.len() - 1
                }),
            };
            (ModelRc::new(VecModel::from(names.into_iter().map(SharedString::from).collect::<Vec<_>>())), at as i32)
        };
        let (names, at) = rows(&found.inputs, &found.default_input, &prefs.input);
        p.set_microphones(names);
        p.set_microphone(at);
        let (names, at) = rows(&found.outputs, &found.default_output, &prefs.output);
        p.set_speakers(names);
        p.set_speaker(at);
        DEVICES.with(|d| *d.borrow_mut() = found);
    });
}

fn load_native(app: &App) -> NativePrefs {
    let json = native_json(app);
    let flag = |k: &str| json.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let gpu = match json.get("gpu").and_then(|v| v.as_str()) {
        Some("dedicated") => Some(true),
        Some("integrated") => Some(false),
        _ => None,
    };
    NativePrefs { reduce_motion: flag("reduceMotion"), reduce_transparency: flag("reduceTransparency"), square_corners: flag("squareCorners"), gpu }
}

fn save_native(app: &App, prefs: NativePrefs) -> std::io::Result<()> {
    // The voice chat settings live in the same file.
    let mut json = native_json(app);
    json["reduceMotion"] = prefs.reduce_motion.into();
    json["reduceTransparency"] = prefs.reduce_transparency.into();
    json["squareCorners"] = prefs.square_corners.into();
    if let Some(dedicated) = prefs.gpu {
        json["gpu"] = (if dedicated { "dedicated" } else { "integrated" }).into();
    }
    std::fs::write(native_prefs_path(app), serde_json::to_vec_pretty(&json).unwrap_or_default())
}

/// Save the graphics choice (1 the card, 0 built-in); says whether it differs from what's running now.
pub fn set_gpu(ui: &AppWindow, app: &App, dedicated: bool) -> bool {
    let mut native = load_native(app);
    native.gpu = Some(dedicated);
    if let Err(e) = save_native(app, native) {
        ctx::toast(ui, "error", "Couldn't save that setting", &ctx::err(e));
    }
    let p = Prefs::get(ui);
    p.set_gpu(dedicated as i32);
    let differs = dedicated != GPU_RUNNING.with(Cell::get);
    p.set_gpu_restart(differs);
    differs
}

// ---------- launcher settings ----------

fn current(app: &App) -> Settings {
    app.block(system::settings_get_with(&app.state))
}

/// Put the saved settings on screen.
fn show(ui: &AppWindow, app: &App) {
    let s = current(app);
    let p = Prefs::get(ui);
    p.set_on_start(if s.close_on_launch { 2 } else if s.keep_launcher_open { 0 } else { 1 });
    p.set_check_updates(s.check_updates_on_start);
    p.set_show_snapshots(s.show_snapshots);
    p.set_discord(s.discord_rich_presence);
    p.set_downloads(s.concurrent_downloads as f32);
    p.set_featured_server(s.featured_server.as_str().into());
    p.set_total_memory(crate::total_memory_mb() as f32);
    p.set_mem_max(s.default_memory_max as f32);
    p.set_mem_min(s.default_memory_min as f32);
    p.set_auto_fps(s.auto_fps);
    p.set_performance_launch(s.performance_launch);
    p.set_fast_gpu(s.fast_gpu);
    p.set_borderless(s.borderless_game);
    p.set_orbit_everywhere(s.orbit_in_every_instance);
    p.set_sync_options(s.sync_game_options);
    p.set_java_path(s.java_path.clone().unwrap_or_default().into());
    p.set_beta_tester(s.beta_tester);
    let native = load_native(app);
    p.set_reduce_motion(native.reduce_motion);
    p.set_reduce_transparency(native.reduce_transparency);
    p.set_rounded(!native.square_corners);
    p.set_gpu(native.gpu.unwrap_or(true) as i32);
    p.set_noise(voice_prefs(app).noise);
    p.set_loaded(true);
}

/// Change one setting and save it now. On failure: say so, and show what is really saved.
fn change(ui: &AppWindow, app: &App, edit: impl FnOnce(&mut Settings)) -> bool {
    let mut s = current(app);
    edit(&mut s);
    match app.block(system::settings_save_with(&app.state, s)) {
        Ok(_) => true,
        Err(e) => {
            ctx::toast(ui, "error", "Couldn't save that setting", &ctx::err(e));
            show(ui, app);
            false
        }
    }
}

fn set_bool(ui: &AppWindow, app: &Arc<App>, key: &str, v: bool) {
    match key {
        "check-updates" => _ = change(ui, app, |s| s.check_updates_on_start = v),
        "show-snapshots" => _ = change(ui, app, |s| s.show_snapshots = v),
        "discord" => _ = change(ui, app, |s| s.discord_rich_presence = v),
        "auto-fps" => _ = change(ui, app, |s| s.auto_fps = v),
        "performance-launch" => _ = change(ui, app, |s| s.performance_launch = v),
        "fast-gpu" => _ = change(ui, app, |s| s.fast_gpu = v),
        "borderless" => _ = change(ui, app, |s| s.borderless_game = v),
        "orbit-everywhere" => _ = change(ui, app, |s| s.orbit_in_every_instance = v),
        "sync-options" => {
            if change(ui, app, |s| s.sync_game_options = v) {
                load_pools(ui, app);
            }
        }
        "beta-tester" => {
            if v {
                // Joining asks first; the toggle stays off until they say yes.
                Prefs::get(ui).set_beta_tester(false);
                confirm(
                    ui,
                    "beta",
                    "Become a beta tester?",
                    "You'll get beta builds of Orbit Launcher and Orbit Client with new features to try. They can have bugs. You can turn this off any time to go back to the stable release.",
                    "Join the beta",
                    false,
                );
            } else if change(ui, app, |s| s.beta_tester = false) {
                crate::news::updates::other_channel(app, ui);
                ctx::toast(ui, "success", "Beta tester is off", "The stable release is offered from now on. Orbit Client goes back to stable at your next launch.");
            }
        }
        "reduce-motion" | "reduce-transparency" | "rounded" => {
            let mut native = load_native(app);
            match key {
                "reduce-motion" => native.reduce_motion = v,
                "reduce-transparency" => native.reduce_transparency = v,
                _ => native.square_corners = !v,
            }
            apply_appearance(ui, native);
            if let Err(e) = save_native(app, native) {
                ctx::toast(ui, "error", "Couldn't save that setting", &ctx::err(e));
            }
        }
        "noise" => change_voice(ui, app, |p| p.noise = v),
        _ => log::warn!("settings: unknown toggle {key}"),
    }
}

fn apply_appearance(ui: &AppWindow, native: NativePrefs) {
    let t = Theme::get(ui);
    t.set_reduce_motion(native.reduce_motion);
    t.set_reduce_transparency(native.reduce_transparency);
    crate::corners::apply(ui, native.square_corners);
}

fn set_number(ui: &AppWindow, app: &Arc<App>, key: &str, v: f32) {
    match key {
        "on-start" => {
            let (keep, close) = match v as i32 {
                0 => (true, false),
                1 => (false, false),
                _ => (false, true),
            };
            change(ui, app, |s| {
                s.keep_launcher_open = keep;
                s.close_on_launch = close;
            });
        }
        "downloads" => _ = change(ui, app, |s| s.concurrent_downloads = (v.round() as usize).clamp(1, 32)),
        "mem-max" => {
            let max = (v.round() as u32).max(512);
            change(ui, app, |s| {
                s.default_memory_max = max;
                s.default_memory_min = s.default_memory_min.min(max);
            });
        }
        "skin-variant" => {
            if let Some(path) = SKIN_FILE.with(|f| f.borrow().clone()) {
                if let Ok(bytes) = std::fs::read(&path) {
                    Prefs::get(ui).set_skin_file_preview(ctx::image_of(&skin_front(&ctx::decode(&bytes), v as i32 == 1)));
                }
            }
        }
        "microphone" | "speaker" => {
            let input = key == "microphone";
            let row = v as usize;
            let id = DEVICES.with(|d| {
                let d = d.borrow();
                let list = if input { &d.inputs } else { &d.outputs };
                if row > list.len() { None } else { Some(row.checked_sub(1).map(|i| list[i].0.clone())) }
            });
            // The "not plugged in" row is what's already chosen.
            let Some(id) = id else { return };
            change_voice(ui, app, |p| if input { p.input = id } else { p.output = id });
        }
        "gpu" => _ = set_gpu(ui, app, v >= 0.5),
        "mem-min" => _ = change(ui, app, |s| s.default_memory_min = (v.round() as u32).clamp(256, s.default_memory_max)),
        _ => log::warn!("settings: unknown number {key}"),
    }
}

fn set_text(app: &Arc<App>, key: &str, text: &str) {
    let key = key.to_string();
    let text = text.trim().to_string();
    let app = app.clone();
    TEXT_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(600), move || {
            let Some(ui) = app.weak.upgrade() else { return };
            match key.as_str() {
                "featured-server" => {
                    let server = if text.is_empty() { orbit_launcher_lib::core::config::DEFAULT_SERVER_ADDRESS.to_string() } else { text.clone() };
                    change(&ui, &app, |s| s.featured_server = server);
                }
                "java-path" => {
                    if change(&ui, &app, |s| s.java_path = (!text.is_empty()).then(|| text.clone())) {
                        mark_chosen_java(&ui, &app);
                    }
                }
                _ => {}
            }
        });
    });
}

// ---------- sheets ----------

fn confirm(ui: &AppWindow, purpose: &str, title: &str, body: &str, label: &str, danger: bool) {
    let p = Prefs::get(ui);
    p.set_confirm_purpose(purpose.into());
    p.set_confirm_title(title.into());
    p.set_confirm_body(body.into());
    p.set_confirm_label(label.into());
    p.set_confirm_danger(danger);
    p.set_confirm_open(true);
}

/// Instances to pick from, the one played last first.
fn pick_instance(ui: &AppWindow, app: &App, purpose: &str, title: &str) {
    let mut list = app.block(inst::instance_list_with(&app.state));
    list.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(a.name.cmp(&b.name)));
    let items: Vec<PickItem> = list
        .iter()
        // Very old versions (alpha/beta) have no shared settings.
        .filter(|i| purpose != "sync" || !i.game_version.starts_with(['a', 'b']))
        .map(|i| {
            let mut sub = format!("{} {}", ctx::loader_label(&i.loader), i.game_version);
            if let Some(p) = &i.last_played {
                sub += &format!(" · played {}", ctx::ago(p));
            }
            PickItem { id: i.id.as_str().into(), name: i.name.as_str().into(), sub: sub.into() }
        })
        .collect();
    let p = Prefs::get(ui);
    p.set_picker_items(ModelRc::new(VecModel::from(items)));
    p.set_picker_purpose(purpose.into());
    p.set_picker_title(title.into());
    p.set_picker_open(true);
}

// ---------- game settings sync ----------

fn load_pools(ui: &AppWindow, app: &App) {
    let on = current(app).sync_game_options;
    let pools = system::options_sync_status_with(&app.state);
    let has = pools.iter().any(|p| p.settings > 0);
    let rows: Vec<PoolRow> = pools
        .iter()
        .map(|p| {
            let label = if p.pool == "legacy" { "Minecraft 1.8 to 1.12" } else { "Minecraft 1.13 and newer" };
            let (title, detail) = if p.settings > 0 {
                let mut from = match &p.source {
                    Some(s) => format!("Last from {} ({})", s.instance_name, s.game_version),
                    None => "Last from an instance".to_string(),
                };
                if let Some(when) = p.source.as_ref().map(|s| ctx::ago(&s.updated)).filter(|w| !w.is_empty()) {
                    from += &format!(", {when}");
                }
                (format!("{} settings shared", p.settings), from)
            } else {
                (
                    "nothing shared yet".to_string(),
                    if on { "Fills in the first time you close a game.".to_string() } else { "Turn sync on, or start from an instance below.".to_string() },
                )
            };
            PoolRow { label: label.into(), title: title.into(), detail: detail.into() }
        })
        .collect();
    let pr = Prefs::get(ui);
    pr.set_pools(ModelRc::new(VecModel::from(rows)));
    pr.set_has_shared(has);
}

// ---------- Java ----------

fn load_java(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    Prefs::get(&ui).set_java_loading(true);
    let a = app.clone();
    app.spawn(async move { java::java_list_with(&a.state).await }, |ui, list| {
        JAVA_LOADED.with(|l| l.set(true));
        let chosen = Prefs::get(ui).get_java_path().to_string();
        let rows: Vec<JavaRow> = list
            .iter()
            .map(|r| JavaRow {
                major: r.major as i32,
                version: r.version.as_str().into(),
                path: r.path.as_str().into(),
                vendor: if r.vendor.is_empty() { r.source.as_str().into() } else { r.vendor.as_str().into() },
                chosen: !chosen.is_empty() && same_path(&chosen, &r.path),
            })
            .collect();
        let p = Prefs::get(ui);
        p.set_runtimes(ModelRc::new(VecModel::from(rows)));
        p.set_java_loading(false);
    });
}

fn same_path(a: &str, b: &str) -> bool {
    a.trim().replace('/', "\\").eq_ignore_ascii_case(&b.trim().replace('/', "\\"))
}

fn mark_chosen_java(ui: &AppWindow, app: &App) {
    let chosen = current(app).java_path.unwrap_or_default();
    let p = Prefs::get(ui);
    let rows: Vec<JavaRow> = (0..slint::Model::row_count(&p.get_runtimes()))
        .filter_map(|i| slint::Model::row_data(&p.get_runtimes(), i))
        .map(|mut r| {
            r.chosen = !chosen.is_empty() && same_path(&chosen, &r.path);
            r
        })
        .collect();
    p.set_runtimes(ModelRc::new(VecModel::from(rows)));
}

fn install_java(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let p = Prefs::get(&ui);
    if p.get_java_installing() {
        return;
    }
    let major = JAVA_MAJORS[(p.get_java_major().max(0) as usize).min(JAVA_MAJORS.len() - 1)];
    p.set_java_installing(true);
    let a = app.clone();
    app.spawn(async move { java::java_install_with(&a.host, &a.state, major).await }, move |ui, result| {
        Prefs::get(ui).set_java_installing(false);
        ctx::progress(ui, "", -1.0);
        match result {
            Ok(runtime) => {
                ctx::toast(ui, "success", &format!("Java {} installed", runtime.major), "");
                if let Some(app) = the_app() {
                    load_java(&app);
                }
            }
            Err(e) => {
                ctx::toast(ui, "error", &format!("Couldn't install Java {major}"), &ctx::err(e));
            }
        }
    });
}

/// A native file picker over the launcher window.
fn pick_file(ui: &AppWindow, title: &str, filter: (&str, &[&str])) -> Option<std::path::PathBuf> {
    use slint::winit_030::WinitWindowAccessor;
    let mut picked = None;
    ui.window().with_winit_window(|w| {
        picked = rfd::FileDialog::new().set_title(title).add_filter(filter.0, filter.1).set_parent(w).pick_file();
    });
    picked
}

// ---------- skin ----------

/// The front of a player, cut from a skin texture (64×64, or the old 64×32), with the outer layer.
fn skin_front(skin: &image::RgbaImage, slim: bool) -> image::RgbaImage {
    use image::imageops::{crop_imm, flip_horizontal, overlay};
    let mut out = image::RgbaImage::new(16, 32);
    let legacy = skin.height() < 64;
    let part = |x: u32, y: u32, w: u32, h: u32| crop_imm(skin, x, y, w, h).to_image();
    let arm = if slim { 3 } else { 4 };
    // base layer
    overlay(&mut out, &part(8, 8, 8, 8), 4, 0);
    overlay(&mut out, &part(20, 20, 8, 12), 4, 8);
    let right_arm = part(44, 20, arm, 12);
    let right_leg = part(4, 20, 4, 12);
    overlay(&mut out, &right_arm, 4 - arm as i64, 8);
    overlay(&mut out, &right_leg, 4, 20);
    if legacy {
        overlay(&mut out, &flip_horizontal(&right_arm), 12, 8);
        overlay(&mut out, &flip_horizontal(&right_leg), 8, 20);
    } else {
        overlay(&mut out, &part(36, 52, arm, 12), 12, 8);
        overlay(&mut out, &part(20, 52, 4, 12), 8, 20);
    }
    // outer layer
    overlay(&mut out, &part(40, 8, 8, 8), 4, 0);
    if !legacy {
        overlay(&mut out, &part(20, 36, 8, 12), 4, 8);
        overlay(&mut out, &part(44, 36, arm, 12), 4 - arm as i64, 8);
        overlay(&mut out, &part(52, 52, arm, 12), 12, 8);
        overlay(&mut out, &part(4, 36, 4, 12), 4, 20);
        overlay(&mut out, &part(4, 52, 4, 12), 8, 20);
    }
    image::imageops::resize(&out, 160, 320, image::imageops::FilterType::Nearest)
}

fn load_skin(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let p = Prefs::get(&ui);
    p.set_skin_loading(true);
    p.set_skin_error("".into());
    let a = app.clone();
    app.spawn(
        async move {
            let current = skin::skin_current_with(&a.state).await?;
            let slim = current.skin.variant == Some(SkinVariant::Slim);
            let texture = match &current.skin.skin_url {
                Some(url) => ctx::fetch_image(&a.state.http, url).await,
                None => None,
            };
            Ok::<_, orbit_launcher_lib::error::LauncherError>((slim, texture.map(|t| ctx::pixels(&skin_front(&t, slim)))))
        },
        |ui, result| {
            let p = Prefs::get(ui);
            p.set_skin_loading(false);
            match result {
                Ok((slim, px)) => {
                    if SKIN_FILE.with(|f| f.borrow().is_none()) {
                        p.set_skin_variant(if slim { 1 } else { 0 });
                    }
                    p.set_skin_has_now(px.is_some());
                    p.set_skin_now(px.map(Image::from_rgba8).unwrap_or_default());
                    if p.get_skin_now().size().width == 0 {
                        p.set_skin_error("Couldn't load your current skin. You can still upload a new one.".into());
                    }
                }
                Err(e) => p.set_skin_error(ctx::err(e).into()),
            }
        },
    );
}

fn choose_skin(ui: &AppWindow) {
    let Some(path) = pick_file(ui, "Choose a skin", ("PNG image", &["png"])) else { return };
    let p = Prefs::get(ui);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            ctx::toast(ui, "error", "Couldn't read that file", &ctx::err(e));
            return;
        }
    };
    if let Err(e) = orbit_launcher_lib::core::skin::skin_dimensions(&bytes) {
        ctx::toast(ui, "error", "That file isn't a skin", &ctx::err(e));
        return;
    }
    let texture = ctx::decode(&bytes);
    let slim = p.get_skin_variant() == 1;
    p.set_skin_file_preview(ctx::image_of(&skin_front(&texture, slim)));
    p.set_skin_file(path.to_string_lossy().to_string().into());
    p.set_skin_error("".into());
    SKIN_FILE.with(|f| *f.borrow_mut() = Some(path.to_string_lossy().to_string()));
}

fn upload_skin(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let Some(path) = SKIN_FILE.with(|f| f.borrow().clone()) else { return };
    let p = Prefs::get(&ui);
    if p.get_skin_uploading() {
        return;
    }
    let variant = if p.get_skin_variant() == 1 { SkinVariant::Slim } else { SkinVariant::Classic };
    p.set_skin_uploading(true);
    let a = app.clone();
    app.spawn(async move { skin::skin_upload_with(&a.state, &path, variant).await }, |ui, result| {
        let p = Prefs::get(ui);
        p.set_skin_uploading(false);
        match result {
            Ok(_) => {
                SKIN_FILE.with(|f| *f.borrow_mut() = None);
                p.set_skin_file("".into());
                ctx::toast(ui, "success", "Skin updated", "It shows in game the next time you join a world.");
                if let Some(app) = the_app() {
                    load_skin(&app);
                    crate::account::refresh(&app);
                }
            }
            Err(e) => {
                ctx::toast(ui, "error", "The skin couldn't be uploaded", &ctx::err(e));
            }
        }
    });
}

// ---------- folders and logs ----------

fn folders(app: &App) -> Vec<(String, String, std::path::PathBuf)> {
    let paths = &app.state.paths;
    vec![
        ("data".into(), "Data folder".into(), paths.root.clone()),
        ("instances".into(), "Instances".into(), paths.instances_dir()),
        ("java".into(), "Java runtimes".into(), paths.java_dir()),
        ("cache".into(), "Cache".into(), paths.cache_dir()),
        ("logs".into(), "Logs".into(), paths.root.join("logs")),
    ]
}

fn reveal(ui: &AppWindow, app: &Arc<App>, id: &str) {
    let Some((_, _, path)) = folders(app).into_iter().find(|f| f.0 == id) else { return };
    let _ = std::fs::create_dir_all(&path);
    let a = app.clone();
    let path = path.to_string_lossy().to_string();
    let _ = ui;
    app.spawn(async move { system::system_reveal_with(&a.state, path).await }, |ui, result| {
        if let Err(e) = result {
            ctx::toast(ui, "error", "Couldn't open that folder", &ctx::err(e));
        }
    });
}

fn get_logs(app: &Arc<App>, id: Option<String>) {
    let Some(ui) = app.weak.upgrade() else { return };
    Prefs::get(&ui).set_logs_busy(true);
    let a = app.clone();
    app.spawn(async move { system::report_collect_with(&a.state, id).await }, |ui, result| {
        Prefs::get(ui).set_logs_busy(false);
        match result {
            Ok(report) => {
                let name = std::path::Path::new(&report.path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                ctx::toast(ui, "success", "Logs saved", &format!("{name} is in your Downloads. Drag it into your report on Discord."));
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't collect the logs", &ctx::err(e));
            }
        }
    });
}

fn show_static(ui: &AppWindow, app: &App) {
    let p = Prefs::get(ui);
    let rows: Vec<FolderRow> = folders(app)
        .into_iter()
        .map(|(id, label, path)| FolderRow { id: id.into(), label: label.into(), path: path.to_string_lossy().to_string().into() })
        .collect();
    p.set_folders(ModelRc::new(VecModel::from(rows)));
    p.set_version(env!("CARGO_PKG_VERSION").into());
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    p.set_platform(format!("{os} · {}", std::env::consts::ARCH).into());
}

/// Load what a section needs when it opens.
fn open_section(app: &Arc<App>, section: &str) {
    let Some(ui) = app.weak.upgrade() else { return };
    match section {
        "java" => {
            if !JAVA_LOADED.with(|l| l.get()) {
                load_java(app);
            }
        }
        "shared" => load_pools(&ui, app),
        "updates" => crate::news::updates::opened(app, &ui),
        "voice" => load_voice(app),
        "skin" => load_skin(app),
        "accounts" => crate::account::refresh(app),
        _ => {}
    }
}

/// A moment after start: which graphics this PC has. With both kinds the choice shows in Settings,
/// and if the player hasn't chosen yet they're asked once. With one kind there's nothing to choose.
fn find_graphics(app: &Arc<App>) {
    app.spawn(
        async {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            tokio::task::spawn_blocking(crate::gpu::detect).await.ok().flatten()
        },
        |ui, found| {
            let p = Prefs::get(ui);
            let Some(gpus) = found else {
                p.set_gpu_choice(false);
                return;
            };
            log::info!("graphics: integrated {:?}, dedicated {:?}", gpus.integrated, gpus.dedicated);
            let plain = |name: String| name.replace("(R)", "").replace("(TM)", "").replace("(C)", "");
            p.set_gpu_integrated(plain(gpus.integrated).into());
            p.set_gpu_dedicated(plain(gpus.dedicated).into());
            p.set_gpu_choice(true);
            let Some(app) = the_app() else { return };
            if load_native(&app).gpu.is_none() {
                if !crate::news::onboarding::add_graphics(ui) {
                    // After the intro and what's new.
                    crate::intro::then(ui, |ui| crate::news::whats_new::then(ui, |ui| Prefs::get(ui).set_gpu_ask_open(true)));
                }
            }
        },
    );
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    // Appearance applies from the start.
    apply_appearance(ui, load_native(app));
    GPU_RUNNING.with(|g| g.set(load_native(app).gpu != Some(false)));
    show(ui, app);
    show_static(ui, app);
    find_graphics(app);

    ctx::on_page(|ui, page| {
        if page != "settings" {
            return;
        }
        let Some(app) = the_app() else { return };
        show(ui, &app);
        let section = Prefs::get(ui).get_section().to_string();
        open_section(&app, &section);
    });
    // Signing in or out changes what the skin section shows.
    ctx::on_event(|ui, event, _| {
        if event == "account://changed" && Prefs::get(ui).get_section() == "skin" {
            if let Some(app) = the_app() {
                load_skin(&app);
            }
        }
    });

    let p = Prefs::get(ui);
    let a = app.clone();
    p.on_show_section(move |s| open_section(&a, &s));
    let a = app.clone();
    p.on_set_bool(move |key, v| {
        if let Some(ui) = a.weak.upgrade() {
            set_bool(&ui, &a, &key, v);
        }
    });
    let a = app.clone();
    p.on_set_number(move |key, v| {
        if let Some(ui) = a.weak.upgrade() {
            set_number(&ui, &a, &key, v);
        }
    });
    // Asked on first start: a choice that differs from what's running now restarts straight away.
    let a = app.clone();
    p.on_gpu_chosen(move |dedicated| {
        if let Some(ui) = a.weak.upgrade() {
            if set_gpu(&ui, &a, dedicated) && !crate::servers::in_the_way(&ui) {
                crate::gpu::restart();
            }
        }
    });
    let a = app.clone();
    p.on_restart(move || {
        if a.weak.upgrade().is_none_or(|ui| !crate::servers::in_the_way(&ui)) {
            crate::gpu::restart();
        }
    });
    let a = app.clone();
    p.on_set_text(move |key, text| set_text(&a, &key, &text));

    let a = app.clone();
    p.on_java_refresh(move || load_java(&a));
    let a = app.clone();
    p.on_java_install(move || install_java(&a));
    let a = app.clone();
    p.on_java_browse(move || {
        let Some(ui) = a.weak.upgrade() else { return };
        let exe: &[&str] = if cfg!(windows) { &["exe"] } else { &["*"] };
        if let Some(path) = pick_file(&ui, "Choose a Java executable", ("Java", exe)) {
            let path = path.to_string_lossy().to_string();
            Prefs::get(&ui).set_java_path(path.as_str().into());
            if change(&ui, &a, |s| s.java_path = Some(path)) {
                mark_chosen_java(&ui, &a);
            }
        }
    });
    let a = app.clone();
    p.on_java_use(move |path| {
        let Some(ui) = a.weak.upgrade() else { return };
        Prefs::get(&ui).set_java_path(path.clone());
        if change(&ui, &a, |s| s.java_path = Some(path.to_string())) {
            mark_chosen_java(&ui, &a);
        }
    });

    let a = app.clone();
    p.on_reveal(move |id| {
        if let Some(ui) = a.weak.upgrade() {
            reveal(&ui, &a, &id);
        }
    });
    let w = ui.as_weak();
    p.on_open_url(move |url| {
        if let Err(e) = system::open_url_with(&url) {
            if let Some(ui) = w.upgrade() {
                ctx::toast(&ui, "error", "Couldn't open your browser", &ctx::err(e));
            }
        }
    });
    let a = app.clone();
    p.on_get_logs(move |with_game| {
        if with_game {
            if let Some(ui) = a.weak.upgrade() {
                pick_instance(&ui, &a, "logs", "Whose game logs?");
            }
        } else {
            get_logs(&a, None);
        }
    });
    let a = app.clone();
    p.on_sync_seed(move || {
        if let Some(ui) = a.weak.upgrade() {
            pick_instance(&ui, &a, "sync", "Start from which instance?");
        }
    });
    let w = ui.as_weak();
    p.on_sync_forget(move || {
        if let Some(ui) = w.upgrade() {
            confirm(&ui, "forget", "Forget the shared settings?", "Instances keep the settings they have now. Nothing is shared again until you close a game with sync on.", "Forget", true);
        }
    });
    let a = app.clone();
    p.on_picked(move |purpose, id| {
        let Some(ui) = a.weak.upgrade() else { return };
        match purpose.as_str() {
            "logs" => get_logs(&a, Some(id.to_string())),
            "sync" => {
                let name = a.block(inst::instance_list_with(&a.state)).into_iter().find(|i| i.id == id.as_str()).map(|i| i.name).unwrap_or_default();
                confirm(
                    &ui,
                    &format!("sync:{id}"),
                    &format!("Use {name}'s settings everywhere?"),
                    &format!("{name}'s current game settings become the shared ones. Other instances get them the next time they start."),
                    "Use these settings",
                    false,
                );
            }
            _ => {}
        }
    });
    let a = app.clone();
    p.on_confirmed(move |purpose| {
        let Some(ui) = a.weak.upgrade() else { return };
        let purpose = purpose.to_string();
        if purpose == "beta" {
            if change(&ui, &a, |s| s.beta_tester = true) {
                Prefs::get(&ui).set_beta_tester(true);
                crate::news::updates::other_channel(&a, &ui);
                ctx::toast(&ui, "success", "You're a beta tester", "Beta builds are offered when there's one newer than yours. Orbit Client updates at your next launch.");
            }
        } else if purpose == "forget" {
            Prefs::get(&ui).set_sync_busy(true);
            let result = system::options_sync_clear_with(&a.state);
            Prefs::get(&ui).set_sync_busy(false);
            match result {
                Ok(()) => _ = ctx::toast(&ui, "success", "Shared settings forgotten", ""),
                Err(e) => _ = ctx::toast(&ui, "error", "Couldn't forget the shared settings", &ctx::err(e)),
            }
            load_pools(&ui, &a);
        } else if let Some(id) = purpose.strip_prefix("sync:") {
            Prefs::get(&ui).set_sync_busy(true);
            let id = id.to_string();
            let st = a.state.clone();
            a.spawn(async move { system::options_sync_seed_with(&st, &id).await }, |ui, result| {
                Prefs::get(ui).set_sync_busy(false);
                match result {
                    Ok(()) => _ = ctx::toast(ui, "success", "Now sharing those settings", "Other instances get them the next time they start."),
                    Err(e) => _ = ctx::toast(ui, "error", "Couldn't share those settings", &ctx::err(e)),
                }
                if let Some(app) = the_app() {
                    load_pools(ui, &app);
                }
            });
        }
    });

    let w = ui.as_weak();
    p.on_skin_choose(move || {
        if let Some(ui) = w.upgrade() {
            choose_skin(&ui);
        }
    });
    let a = app.clone();
    p.on_skin_upload(move || upload_skin(&a));
    let a = app.clone();
    p.on_skin_reload(move || {
        SKIN_FILE.with(|f| *f.borrow_mut() = None);
        if let Some(ui) = a.weak.upgrade() {
            Prefs::get(&ui).set_skin_file("".into());
        }
        load_skin(&a);
    });
}
