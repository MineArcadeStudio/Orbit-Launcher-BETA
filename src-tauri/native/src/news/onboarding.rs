//! First run: welcome, Orbit Client, sign in. Shown once, after the splash, to someone new (no
//! instances and no accounts yet; someone updating from an older launcher never sees it).
//! `"onboarded": "replay"` in native-news.json shows it again, like the web launcher's localStorage flag.

use std::sync::Arc;

use orbit_launcher_lib::commands::{auth, orbit};
use slint::{ComponentHandle, Global};

use crate::ctx::{self, App};
use crate::{Accounts, AppWindow, Onboarding};

fn should_show(app: &App) -> bool {
    let prefs = super::prefs(app);
    match prefs.get("onboarded") {
        Some(serde_json::Value::String(s)) if s == "replay" => return true,
        Some(v) if !v.is_null() && v != &serde_json::Value::Bool(false) => return false,
        _ => {}
    }
    // The shared native-ui.json may carry the flag too.
    let shared = std::fs::read_to_string(app.state.paths.root.join("native-ui.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    if shared.as_ref().and_then(|v| v.get("onboarded")).is_some_and(|v| v.as_bool() != Some(false) && !v.is_null()) {
        return false;
    }
    let has_accounts = !app.block(auth::accounts_with(&app.state)).is_empty();
    let has_instances = app.block(async { !app.state.instances.read().await.instances.is_empty() });
    if has_accounts || has_instances {
        mark_done(app);
        return false;
    }
    true
}

fn mark_done(app: &App) {
    super::save_prefs(app, |p| {
        p.insert("onboarded".into(), true.into());
    });
}

fn orbit_installed(app: &App) -> bool {
    app.block(async { app.state.instances.read().await.instances.iter().any(orbit::is_orbit) })
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let g = Onboarding::get(ui);
    {
        let app = app.clone();
        g.on_finish(move || {
            mark_done(&app);
            if let Some(ui) = app.weak.upgrade() {
                Onboarding::get(&ui).set_open(false);
            }
        });
    }
    {
        let app = app.clone();
        g.on_sign_in(move || {
            mark_done(&app);
            if let Some(ui) = app.weak.upgrade() {
                Onboarding::get(&ui).set_open(false);
                Accounts::get(&ui).invoke_open_menu();
            }
        });
    }
    {
        let app = app.clone();
        g.on_install_orbit(move || install_orbit(&app));
    }

    if !should_show(app) {
        return;
    }
    g.set_step(0);
    g.set_orbit_installed(orbit_installed(app));
    // After the splash has gone.
    let weak = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(900), move || {
        if let Some(ui) = weak.upgrade() {
            Onboarding::get(&ui).set_open(true);
        }
    });
}

fn install_orbit(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let g = Onboarding::get(&ui);
    if g.get_orbit_busy() {
        return;
    }
    g.set_orbit_busy(true);
    g.set_orbit_note("".into());
    let app2 = app.clone();
    app.spawn(
        async move { orbit::orbit_client_install_with(&app2.host, &app2.state).await.map(|_| ()).map_err(ctx::err) },
        |ui, result| {
            let g = Onboarding::get(ui);
            g.set_orbit_busy(false);
            ctx::progress(ui, "", -1.0);
            crate::lobby::refresh();
            match result {
                Ok(()) => {
                    g.set_orbit_installed(true);
                    ctx::toast(ui, "success", "Orbit Client is installed", "It's first on the Play page.");
                }
                Err(e) => {
                    g.set_orbit_note(format!("It didn't install. {e}").into());
                    ctx::toast(ui, "error", "Orbit Client didn't install", &e);
                }
            }
        },
    );
}
