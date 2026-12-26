//! First run: welcome, graphics, importing, Orbit Client, sign in. Shown once, after the splash, to someone new (no
//! instances and no accounts yet; someone updating from an older launcher never sees it).
//! `"onboarded": "replay"` in native-news.json shows it again, like the web launcher's localStorage flag.

use std::cell::Cell;
use std::sync::Arc;

use orbit_launcher_lib::commands::{auth, orbit};
use slint::{Global, Model};

use crate::ctx::{self, App};
use crate::{create, settings, Accounts, AppWindow, Create, Onboarding};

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

#[derive(Clone, Copy, Default)]
struct Extra {
    /// The setup is showing, or about to.
    running: bool,
    graphics: bool,
    import: bool,
}

thread_local! {
    static EXTRA: Cell<Extra> = Cell::default();
}

/// Where Graphics, Import, Orbit Client and Sign in come, after Welcome (0). -1: not on this PC.
fn places(extra: Extra) -> [i32; 4] {
    let mut last = 0;
    [extra.graphics, extra.import, true, true].map(|on| {
        last += on as i32;
        if on { last } else { -1 }
    })
}

/// Welcome, Graphics, Import, Orbit Client, Sign in: only the ones this PC needs. One that turns up while
/// the setup is open slots in without moving the player off the step they're on.
fn lay_out(ui: &AppWindow) {
    let g = Onboarding::get(ui);
    let extra = EXTRA.get();
    let was = [g.get_at_graphics(), g.get_at_import(), g.get_at_client(), g.get_at_signin()];
    let now = places(extra);
    let step = was.iter().position(|w| *w == g.get_step()).map_or(0, |i| now[i].max(0));
    g.set_at_graphics(now[0]);
    g.set_at_import(now[1]);
    g.set_at_client(now[2]);
    g.set_at_signin(now[3]);
    g.set_steps(now[3] + 1);
    g.set_step(step);
}

/// This PC has two kinds of graphics and nobody has picked. False when there's no setup to ask it in.
pub fn add_graphics(ui: &AppWindow) -> bool {
    let mut extra = EXTRA.get();
    if extra.running {
        extra.graphics = true;
        EXTRA.set(extra);
        lay_out(ui);
    }
    extra.running
}

/// The setup is over. The graphics picked count from the next start.
fn close(app: &App, ui: &AppWindow) {
    mark_done(app);
    let g = Onboarding::get(ui);
    g.set_open(false);
    let extra = EXTRA.replace(Extra::default());
    if extra.graphics {
        settings::set_gpu(ui, app, g.get_dedicated());
    }
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let g = Onboarding::get(ui);
    {
        let app = app.clone();
        g.on_finish(move || {
            if let Some(ui) = app.weak.upgrade() {
                close(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        g.on_sign_in(move || {
            if let Some(ui) = app.weak.upgrade() {
                close(&app, &ui);
                Accounts::get(&ui).invoke_open_menu();
            }
        });
    }
    {
        let app = app.clone();
        g.on_install_orbit(move || install_orbit(&app));
    }

    let new_player = should_show(app);
    super::whats_new::init(app, ui, new_player);
    if !new_player {
        return;
    }
    EXTRA.set(Extra { running: true, ..Extra::default() });
    lay_out(ui);
    g.set_art(crate::intro::still(66));
    g.set_orbit_installed(orbit_installed(app));
    create::find_launchers(app, ui, false, |ui| {
        let mut extra = EXTRA.get();
        if extra.running && Create::get(ui).get_launchers().iter().any(|l| l.count > 0) {
            extra.import = true;
            EXTRA.set(extra);
            lay_out(ui);
        }
    });
    // After the splash or the intro has gone.
    crate::intro::then(ui, |ui| Onboarding::get(ui).set_open(true));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_steps_this_pc_needs() {
        let at = |graphics, import| places(Extra { running: true, graphics, import });
        assert_eq!(at(true, true), [1, 2, 3, 4]);
        assert_eq!(at(false, true), [-1, 1, 2, 3]);
        assert_eq!(at(true, false), [1, -1, 2, 3]);
        assert_eq!(at(false, false), [-1, -1, 1, 2]);
    }
}
