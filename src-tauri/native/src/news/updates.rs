//! What Settings > Updates shows: the launcher's own (public latest.json feeds, download with progress, install when the
//! player says so) and Orbit Client's (a new release for the instances that have it).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use orbit_launcher_lib::commands::orbit;
use orbit_launcher_lib::commands::updater::{self, NativeUpdate};
use orbit_launcher_lib::core::download::get_json;
use orbit_launcher_lib::core::instance::game_dir;
use orbit_launcher_lib::core::path_security::is_safe_filename;
use slint::Global;

use crate::ctx::{self, App};
use crate::{AppWindow, News, Prefs, Shell};

thread_local! {
    static LAUNCHER: RefCell<Option<NativeUpdate>> = const { RefCell::new(None) };
    static INSTALLER: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// Orbit Client release tag and the instances due for it (id, name).
    static CLIENT: RefCell<Option<(String, Vec<(String, String)>)>> = const { RefCell::new(None) };
    static CLIENT_TOASTED: RefCell<String> = const { RefCell::new(String::new()) };
    static TIMER: slint::Timer = slint::Timer::default();
    /// When both were last looked for, and what's still being asked.
    static CHECKED: std::cell::Cell<Option<chrono::DateTime<chrono::Utc>>> = const { std::cell::Cell::new(None) };
    static ASKING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The running build's version. Debug builds can pretend to be older to try the update path.
pub fn current_version() -> String {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("ORBIT_NATIVE_PRETEND_VERSION") {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// A new update was found: the Settings tab says so until Updates has been open.
fn new_update(ui: &AppWindow) {
    Shell::get(ui).set_update_waiting(!looking(ui));
}

/// Is Settings > Updates on screen?
fn looking(ui: &AppWindow) -> bool {
    crate::Nav::get(ui).get_page() == "settings" && Prefs::get(ui).get_section() == "updates"
}

fn show_updates(ui: &AppWindow) {
    Prefs::get(ui).set_section("updates".into());
    if crate::Nav::get(ui).get_page() == "settings" {
        opened_section(ui);
    } else {
        crate::Nav::get(ui).invoke_show("settings".into());
    }
}

fn opened_section(ui: &AppWindow) {
    Prefs::get(ui).invoke_show_section("updates".into());
}

/// Settings > Updates was opened. What it says is at most ten minutes old.
pub fn opened(app: &Arc<App>, ui: &AppWindow) {
    Shell::get(ui).set_update_waiting(false);
    say_when(ui);
    if CHECKED.with(|c| c.get()).is_none_or(|t| (chrono::Utc::now() - t).num_minutes() >= 10) {
        check_now(app);
    }
}

/// Looks for both, now.
pub fn check_now(app: &Arc<App>) {
    check_launcher(app, false);
    check_client(app, false);
}

fn asking(ui: &AppWindow, by: i32) {
    let left = ASKING.with(|a| {
        a.set(a.get().saturating_add_signed(by));
        a.get()
    });
    News::get(ui).set_checking(left > 0);
}

fn say_when(ui: &AppWindow) {
    let said = CHECKED.with(|c| c.get()).map(|t| format!("You have the newest version. Checked {}.", ctx::ago(&t.to_rfc3339())));
    if let Some(said) = said {
        News::get(ui).set_launcher_idle(said.into());
    }
}

/// Beta testers and others are offered different versions.
pub fn other_channel(app: &Arc<App>, ui: &AppWindow) {
    let news = News::get(ui);
    if ["available", "failed"].contains(&news.get_launcher_stage().as_str()) {
        LAUNCHER.with(|l| *l.borrow_mut() = None);
        news.set_launcher_stage("".into());
    }
    check_now(app);
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let news = News::get(ui);
    {
        let app = app.clone();
        news.on_update_launcher(move || download(&app));
    }
    {
        let app = app.clone();
        news.on_install_launcher(move || install(&app));
    }
    {
        let app = app.clone();
        news.on_update_client(move || update_client(&app));
    }
    {
        let app = app.clone();
        news.on_check_now(move || check_now(&app));
    }

    // Shortly after startup (if the player wants that), then Orbit Client every 30 minutes.
    let check_on_start = app.block(orbit_launcher_lib::commands::system::settings_get_with(&app.state)).check_updates_on_start;
    if check_on_start {
        let app2 = app.clone();
        slint::Timer::single_shot(std::time::Duration::from_secs(3), move || check_launcher(&app2, true));
    }
    let app2 = app.clone();
    slint::Timer::single_shot(std::time::Duration::from_secs(5), move || check_client(&app2, true));
    let app2 = app.clone();
    TIMER.with(|t| t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(30 * 60), move || check_client(&app2, true)));
}

// ---------- the launcher ----------

fn launcher_status(u: &NativeUpdate) -> String {
    if u.downgrade {
        format!("Going back to the stable release. You have {}.", u.current_version)
    } else if u.beta {
        format!("A beta build. You have {}.", u.current_version)
    } else {
        format!("You have {}.", u.current_version)
    }
}

/// Look for a newer launcher. `startup` says so with a notification too.
pub fn check_launcher(app: &Arc<App>, startup: bool) {
    let Some(ui) = app.weak.upgrade() else { return };
    // one that's downloading or downloaded stays
    if ["downloading", "ready"].contains(&News::get(&ui).get_launcher_stage().as_str()) {
        return;
    }
    asking(&ui, 1);
    let app2 = app.clone();
    let current = current_version();
    app.spawn(async move { updater::native_check(&app2.state, &current).await.map_err(ctx::err) }, move |ui, found| {
        asking(ui, -1);
        let news = News::get(ui);
        if ["downloading", "ready"].contains(&news.get_launcher_stage().as_str()) {
            return;
        }
        let update = match found {
            Ok(Some(u)) => u,
            Ok(None) => {
                CHECKED.with(|c| c.set(Some(chrono::Utc::now())));
                LAUNCHER.with(|l| *l.borrow_mut() = None);
                news.set_launcher_stage("".into());
                say_when(ui);
                return;
            }
            Err(e) => {
                log::warn!("news: launcher update check failed: {e}");
                news.set_launcher_idle("Couldn't check for updates. Are you online?".into());
                return;
            }
        };
        CHECKED.with(|c| c.set(Some(chrono::Utc::now())));
        let known = LAUNCHER.with(|l| l.borrow().as_ref().is_some_and(|k| k.version == update.version));
        if known {
            return;
        }
        log::info!("news: Orbit Launcher {} is available", update.version);
        news.set_launcher_stage("available".into());
        news.set_launcher_version(update.version.clone().into());
        news.set_launcher_current(update.current_version.clone().into());
        news.set_launcher_status(launcher_status(&update).into());
        let title = if update.downgrade { format!("Go back to Orbit Launcher {}", update.version) } else { format!("Orbit Launcher {} is out", update.version) };
        let body = format!("You have {}.", update.current_version);
        LAUNCHER.with(|l| *l.borrow_mut() = Some(update));
        new_update(ui);
        if startup {
            let action: Rc<dyn Fn(&AppWindow)> = Rc::new(|ui: &AppWindow| News::get(ui).invoke_update_launcher());
            ctx::toast_with(ui, "info", &title, &body, "Update", Some(action));
        }
    });
}

fn download(app: &Arc<App>) {
    let Some(update) = LAUNCHER.with(|l| l.borrow().clone()) else { return };
    let Some(ui) = app.weak.upgrade() else { return };
    let news = News::get(&ui);
    if news.get_launcher_stage() == "downloading" {
        return;
    }
    news.set_launcher_stage("downloading".into());
    news.set_launcher_progress(-1.0);
    news.set_launcher_status("Starting the download…".into());
    show_updates(&ui);

    let app2 = app.clone();
    let weak = app.weak.clone();
    let last = Arc::new(AtomicI64::new(-1));
    app.spawn(
        async move {
            let progress = move |done: u64, total: Option<u64>| {
                // A step a percent (or a megabyte when the size isn't known) is plenty.
                let step = match total {
                    Some(t) if t > 0 => (done * 100 / t) as i64,
                    _ => (done / 1_048_576) as i64,
                };
                if last.swap(step, Ordering::Relaxed) == step {
                    return;
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let news = News::get(&ui);
                    if news.get_launcher_stage() != "downloading" {
                        return;
                    }
                    match total {
                        Some(t) if t > 0 => {
                            news.set_launcher_progress((done as f64 / t as f64) as f32);
                            news.set_launcher_status(format!("Downloading… {} of {}", ctx::size_label(done), ctx::size_label(t)).into());
                        }
                        _ => news.set_launcher_status(format!("Downloading… {}", ctx::size_label(done)).into()),
                    }
                });
            };
            updater::native_download(&app2.state, &update, progress).await.map_err(ctx::err)
        },
        |ui, result| {
            let news = News::get(ui);
            match result {
                Ok(path) => {
                    INSTALLER.with(|i| *i.borrow_mut() = Some(path));
                    news.set_launcher_stage("ready".into());
                    news.set_launcher_progress(1.0);
                    news.set_launcher_status("Downloaded and checked. Install it to finish the update.".into());
                    let version = news.get_launcher_version();
                    let action: Rc<dyn Fn(&AppWindow)> = Rc::new(|ui: &AppWindow| News::get(ui).set_confirm_install(true));
                    ctx::toast_with(ui, "success", &format!("Orbit Launcher {version} is ready to install"), "", "Install", Some(action));
                }
                Err(e) => {
                    log::warn!("news: launcher update download failed: {e}");
                    news.set_launcher_stage("failed".into());
                    news.set_launcher_progress(-1.0);
                    news.set_launcher_status(format!("The download didn't finish. {e}").into());
                    ctx::toast(ui, "error", "The update didn't download", &e);
                }
            }
        },
    );
}

fn install(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let news = News::get(&ui);
    let (Some(path), Some(update)) = (INSTALLER.with(|i| i.borrow().clone()), LAUNCHER.with(|l| l.borrow().clone())) else {
        news.set_confirm_install(false);
        return;
    };
    if crate::servers::in_the_way(&ui) {
        news.set_confirm_install(false);
        return;
    }
    news.set_installing(true);
    match updater::native_run_installer(&path, &update.current_version, &update.version) {
        Ok(true) => {
            log::info!("news: installer started, closing");
            news.set_launcher_status("Installing. Orbit Launcher opens again when it's done.".into());
            slint::Timer::single_shot(std::time::Duration::from_millis(700), || {
                let _ = slint::quit_event_loop();
            });
        }
        Ok(false) => {
            news.set_installing(false);
            news.set_confirm_install(false);
            ctx::toast(&ui, "info", "The installer's folder is open", "Run it to finish the update.");
        }
        Err(e) => {
            news.set_installing(false);
            news.set_confirm_install(false);
            ctx::toast(&ui, "error", "The installer didn't start", &ctx::err(e));
        }
    }
}

// ---------- Orbit Client ----------

const CLIENT_STABLE: &str = "https://api.github.com/repos/MineArcadeStudio/OrbitClient/releases/latest";
const CLIENT_BETA: &str = "https://api.github.com/repos/MineArcadeStudio/Orbit-Client-BETA/releases/latest";

fn semver(tag: &str) -> Option<(Vec<u64>, bool, String)> {
    let t = tag.trim_start_matches('v');
    let (core, pre) = t.split_once('-').map(|(c, p)| (c, p.to_string())).unwrap_or((t, String::new()));
    let nums: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    Some((nums?, pre.is_empty(), pre))
}

/// `a` is a newer version than `b`.
fn newer(a: &str, b: &str) -> bool {
    match (semver(a), semver(b)) {
        (Some((an, ar, ap)), Some((bn, br, bp))) => {
            if an != bn {
                return an > bn;
            }
            if ar != br {
                return ar;
            }
            // Pre-releases: compare dotted parts, numbers as numbers.
            let parts = |p: &str| p.split('.').map(|x| x.parse::<u64>().map(Ok).unwrap_or_else(|_| Err(x.to_string()))).collect::<Vec<_>>();
            parts(&ap) > parts(&bp)
        }
        _ => false,
    }
}

/// The jar Orbit Client publishes for a Minecraft version (as the backend picks it).
fn has_jar_for(release: &serde_json::Value, game_version: &str) -> bool {
    let names: Vec<&str> = release
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|x| x.get("name").and_then(|n| n.as_str())).collect())
        .unwrap_or_default();
    let jars: Vec<&&str> = names.iter().filter(|n| n.starts_with("orbit-client-") && n.ends_with(".jar") && !n.ends_with("-sources.jar")).collect();
    let suffix = format!("+{game_version}.jar");
    jars.iter().any(|n| n.ends_with(&suffix)) || jars.iter().any(|n| !n.contains('+'))
}

enum Client {
    NotUsed,
    /// (instances that have it, its newest version)
    Newest(usize, String),
    /// (release tag, instances that should get it)
    Due(String, Vec<(String, String)>),
}

async fn client_now(app: &App) -> Result<Client, String> {
    let state = &app.state;
    let tracked: Vec<_> = state
        .instances
        .read()
        .await
        .instances
        .iter()
        .filter(|i| i.installed_projects.iter().any(|p| p.project_id == orbit::PROJECT_ID))
        .cloned()
        .collect();
    if tracked.is_empty() {
        return Ok(Client::NotUsed);
    }
    let have = tracked.len();
    let stable = get_json::<serde_json::Value>(&state.http, CLIENT_STABLE).await;
    let release = if state.settings.read().await.beta_tester {
        match (stable, get_json::<serde_json::Value>(&state.http, CLIENT_BETA).await) {
            (Ok(s), Ok(b)) => {
                let tag = |r: &serde_json::Value| r.get("tag_name").and_then(|t| t.as_str()).unwrap_or("").to_string();
                if newer(&tag(&b), &tag(&s)) { b } else { s }
            }
            (Ok(r), Err(_)) | (Err(_), Ok(r)) => r,
            (Err(e), Err(_)) => return Err(ctx::err(e)),
        }
    } else {
        stable.map_err(ctx::err)?
    };
    let Some(tag) = release.get("tag_name").and_then(|t| t.as_str()).map(String::from) else { return Err("The newest release has no version.".into()) };
    let mut due = Vec::new();
    for instance in tracked {
        let Some(current) = instance.installed_projects.iter().find(|p| p.project_id == orbit::PROJECT_ID) else { continue };
        let mods = game_dir(&state.paths, &instance).join("mods");
        // A jar the player removed or disabled is left alone, like the web launcher does.
        let present = current.files.iter().any(|f| is_safe_filename(f) && mods.join(f).is_file());
        if current.version_id != tag && present && has_jar_for(&release, &instance.game_version) {
            due.push((instance.id.clone(), instance.name.clone()));
        }
    }
    Ok(if due.is_empty() { Client::Newest(have, tag) } else { Client::Due(tag, due) })
}

/// "A", "A and B", "A, B and C".
fn names(list: &[String]) -> String {
    match list.len() {
        0 => String::new(),
        1 => list[0].clone(),
        n => format!("{} and {}", list[..n - 1].join(", "), list[n - 1]),
    }
}

pub fn check_client(app: &Arc<App>, notify: bool) {
    let Some(ui) = app.weak.upgrade() else { return };
    if News::get(&ui).get_client_stage() == "updating" {
        return;
    }
    asking(&ui, 1);
    let app2 = app.clone();
    app.spawn(async move { client_now(&app2).await }, move |ui, result| {
        asking(ui, -1);
        let news = News::get(ui);
        if news.get_client_stage() == "updating" {
            return;
        }
        match result {
            Ok(Client::Due(tag, due)) => {
                let where_ = names(&due.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>());
                news.set_client_stage("available".into());
                news.set_client_version(tag.trim_start_matches('v').into());
                news.set_client_where(where_.clone().into());
                CLIENT.with(|c| *c.borrow_mut() = Some((tag.clone(), due)));
                let first_time = CLIENT_TOASTED.with(|t| std::mem::replace(&mut *t.borrow_mut(), tag.clone()) != tag);
                if first_time {
                    new_update(ui);
                }
                if notify && first_time {
                    let action: Rc<dyn Fn(&AppWindow)> = Rc::new(|ui: &AppWindow| News::get(ui).invoke_update_client());
                    ctx::toast_with(ui, "info", &format!("Orbit Client {} is out", tag.trim_start_matches('v')), &format!("For {where_}."), "Update", Some(action));
                }
            }
            Ok(now) => {
                news.set_client_stage("".into());
                CLIENT.with(|c| *c.borrow_mut() = None);
                let (title, said) = match now {
                    Client::Newest(n, tag) => (format!("Version {}", tag.trim_start_matches('v')), if n == 1 { "The instance that has it is up to date.".to_string() } else { format!("The {n} instances that have it are up to date.") }),
                    _ => ("Not installed".into(), "None of your instances has it. You can add it on an instance's page.".into()),
                };
                news.set_client_idle_title(title.into());
                news.set_client_idle(said.into());
            }
            Err(e) => {
                log::warn!("news: Orbit Client update check failed: {e}");
                news.set_client_idle("Couldn't check for updates. Are you online?".into());
            }
        }
    });
}

fn update_client(app: &Arc<App>) {
    let Some((tag, due)) = CLIENT.with(|c| c.borrow().clone()) else { return };
    let Some(ui) = app.weak.upgrade() else { return };
    let news = News::get(&ui);
    if news.get_client_stage() == "updating" {
        return;
    }
    news.set_client_stage("updating".into());
    let app2 = app.clone();
    app.spawn(
        async move {
            let mut updated = Vec::new();
            let mut skipped = Vec::new();
            let mut failed = Vec::new();
            for (id, name) in due {
                // The game holds its jars open: a running instance updates when it next starts.
                if app2.state.is_running(&id).await {
                    skipped.push(name);
                    continue;
                }
                match orbit::update_jar(&app2.host, &app2.state, &id).await {
                    Ok(_) => updated.push(name),
                    Err(e) => {
                        log::warn!("news: Orbit Client update of {id} failed: {e}");
                        failed.push(ctx::err(e));
                    }
                }
            }
            (updated, skipped, failed)
        },
        move |ui, (updated, skipped, failed)| {
            ctx::progress(ui, "", -1.0);
            let news = News::get(ui);
            news.set_client_stage("".into());
            CLIENT.with(|c| *c.borrow_mut() = None);
            crate::lobby::refresh();
            if !updated.is_empty() {
                let they = if updated.len() > 1 { "they start" } else { "it starts" };
                ctx::toast(ui, "success", &format!("Orbit Client updated to {}", tag.trim_start_matches('v')), &format!("In {}. It loads the next time {they}.", names(&updated)));
            }
            if !skipped.is_empty() {
                ctx::toast(ui, "info", "Some instances are running", &format!("{} updates the next time it starts.", names(&skipped)));
            }
            if let Some(e) = failed.first() {
                ctx::toast(ui, "error", "Orbit Client didn't update", e);
            }
            if let Some(app) = super::APP.with(|a| a.borrow().clone()) {
                check_client(&app, false);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert!(newer("v1.1.12", "v1.1.11"));
        assert!(newer("v1.1.12", "v1.1.12-beta.2"));
        assert!(newer("v1.1.12-beta.10", "v1.1.12-beta.9"));
        assert!(!newer("v1.1.11", "v1.1.11"));
        assert!(!newer("junk", "v1.0.0"));
    }
}
