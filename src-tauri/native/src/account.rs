//! Accounts: the capsule in the top bar, its menu (switch, sign out, add), and Microsoft sign-in.
//!
//! Sign-in uses Microsoft's device code flow (`auth::device_login_*_with`): the launcher shows a
//! short code, opens microsoft.com/link in the player's browser, and waits there. The launcher's
//! app registration allows that flow, but has no loopback redirect, so "browser + localhost" can't
//! work, and the native app has no web view to catch the usual redirect in.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::commands::{auth, system};
use slint::{Global, Image, ModelRc, VecModel};

use crate::ctx::{self, App, Pixels};
use crate::{AccountRow, Accounts, AppWindow};

thread_local! {
    static ROWS: Rc<VecModel<AccountRow>> = Rc::new(VecModel::default());
    /// The sign-in that is running, so Cancel (or a new sign-in) can stop it.
    static SIGNIN: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
}

/// Faces by skin url (or uuid), cut once.
static FACES: Mutex<Option<HashMap<String, Pixels>>> = Mutex::new(None);

struct Entry {
    uuid: String,
    name: String,
    skin_url: Option<String>,
    active: bool,
}

fn read_store(app: &App) -> Vec<Entry> {
    app.block(async {
        let store = app.state.accounts.read().await;
        store
            .accounts
            .iter()
            .map(|a| Entry {
                uuid: a.uuid.clone(),
                name: a.username.clone(),
                skin_url: a.skin_url.clone(),
                active: store.active.as_deref() == Some(a.uuid.as_str()),
            })
            .collect()
    })
}

fn face_key(e: &Entry) -> String {
    e.skin_url.clone().unwrap_or_else(|| e.uuid.clone())
}

fn cached_face(key: &str) -> Option<Image> {
    FACES.lock().unwrap().as_ref().and_then(|m| m.get(key).cloned()).map(Image::from_rgba8)
}

/// Re-read the accounts and show them (capsule, menu, Settings > Accounts). Others call this too.
pub fn refresh(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let list = read_store(app);
    let active = list.iter().find(|a| a.active).or(list.first());
    let g = Accounts::get(&ui);
    g.set_signed_in(active.is_some());
    match active {
        Some(a) => {
            g.set_name(a.name.as_str().into());
            g.set_active_uuid(a.uuid.as_str().into());
            g.set_head(cached_face(&face_key(a)).unwrap_or_default());
        }
        None => {
            g.set_name("".into());
            g.set_active_uuid("".into());
            g.set_head(Default::default());
        }
    }
    let rows: Vec<AccountRow> = list
        .iter()
        .map(|a| AccountRow { uuid: a.uuid.as_str().into(), name: a.name.as_str().into(), head: cached_face(&face_key(a)).unwrap_or_default(), active: a.active })
        .collect();
    ROWS.with(|m| m.set_vec(rows));

    // Faces we don't have yet, off the UI thread.
    for entry in list.into_iter().filter(|e| cached_face(&face_key(e)).is_none()) {
        let app2 = app.clone();
        let key = face_key(&entry);
        app.spawn(
            async move {
                let face = match &entry.skin_url {
                    Some(url) => ctx::fetch_image(&app2.state.http, url).await.map(|skin| ctx::face_from_skin(&skin)),
                    None => None,
                };
                let face = match face {
                    Some(f) => Some(f),
                    None => ctx::fetch_image(&app2.state.http, &format!("https://mc-heads.net/avatar/{}/64", entry.uuid)).await,
                };
                face.map(|f| ctx::pixels(&f))
            },
            move |ui, px| {
                let Some(px) = px else { return };
                FACES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, px);
                if let Some(app) = APP.with(|a| a.borrow().clone()) {
                    let _ = ui;
                    refresh_faces(&app);
                }
            },
        );
    }
}

/// Only puts newly fetched faces in place (no new fetches).
fn refresh_faces(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let list = read_store(app);
    if let Some(a) = list.iter().find(|a| a.active).or(list.first()) {
        Accounts::get(&ui).set_head(cached_face(&face_key(a)).unwrap_or_default());
    }
    let rows: Vec<AccountRow> = list
        .iter()
        .map(|a| AccountRow { uuid: a.uuid.as_str().into(), name: a.name.as_str().into(), head: cached_face(&face_key(a)).unwrap_or_default(), active: a.active })
        .collect();
    ROWS.with(|m| m.set_vec(rows));
}

/// Tell the other areas (friends, lobby) that the account changed.
fn changed(app: &Arc<App>, ui: &AppWindow) {
    refresh(app);
    ctx::fire_event(ui, "account://changed", &serde_json::Value::Null);
}

fn stop_signin() {
    if let Some(flag) = SIGNIN.with(|s| s.borrow_mut().take()) {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Start a Microsoft sign-in: get a code, open the page, wait.
pub fn sign_in(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    stop_signin();
    let flag = Arc::new(AtomicBool::new(false));
    SIGNIN.with(|s| *s.borrow_mut() = Some(flag.clone()));
    let g = Accounts::get(&ui);
    g.set_menu_open(false);
    g.set_signin_stage("starting".into());
    g.set_signin_code("".into());
    g.set_signin_error("".into());
    g.set_signin_open(true);

    let app2 = app.clone();
    let flag2 = flag.clone();
    app.spawn(async move { auth::device_login_start_with(&app2.state).await }, move |ui, result| {
        if flag2.load(Ordering::Relaxed) {
            return;
        }
        let g = Accounts::get(ui);
        let login = match result {
            Ok(login) => login,
            Err(e) => {
                g.set_signin_error(ctx::err(e).into());
                g.set_signin_stage("error".into());
                return;
            }
        };
        g.set_signin_code(login.user_code.as_str().into());
        g.set_signin_url(login.verification_uri.as_str().into());
        g.set_signin_stage("code".into());
        // ORBIT_NATIVE_NO_BROWSER: for screenshot runs, which must not open the real browser.
        if std::env::var_os("ORBIT_NATIVE_NO_BROWSER").is_none() {
            if let Err(e) = system::open_url_with(&login.verification_uri) {
                log::warn!("couldn't open the sign-in page: {e}");
            }
        }
        let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
        let app2 = app.clone();
        let flag3 = flag2.clone();
        app.spawn(
            async move { auth::device_login_finish_with(&app2.state, &login, &flag3).await },
            move |ui, result| {
                if flag2.load(Ordering::Relaxed) {
                    return;
                }
                SIGNIN.with(|s| s.borrow_mut().take());
                let g = Accounts::get(ui);
                match result {
                    Ok(account) => {
                        g.set_signin_open(false);
                        if let Some(app) = APP.with(|a| a.borrow().clone()) {
                            changed(&app, ui);
                        }
                        ctx::toast(ui, "success", &format!("Signed in as {}", account.username), "");
                    }
                    Err(e) => {
                        g.set_signin_error(ctx::err(e).into());
                        g.set_signin_stage("error".into());
                    }
                }
            },
        );
    });
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    ROWS.with(|m| Accounts::get(ui).set_list(ModelRc::from(m.clone())));
    refresh(app);
    // Skin urls older sign-ins never saved: filled in the background, then the faces follow.
    {
        let app2 = app.clone();
        app.spawn(async move { auth::accounts_with(&app2.state).await }, |_, _| {
            if let Some(app) = APP.with(|a| a.borrow().clone()) {
                refresh(&app);
            }
        });
    }

    let g = Accounts::get(ui);
    let a = app.clone();
    g.on_open_menu(move || {
        let Some(ui) = a.weak.upgrade() else { return };
        if ROWS.with(|m| slint::Model::row_count(&**m) > 0) {
            Accounts::get(&ui).set_menu_open(true);
        } else {
            sign_in(&a);
        }
    });
    let a = app.clone();
    g.on_add_account(move || sign_in(&a));
    let a = app.clone();
    g.on_signin_retry(move || sign_in(&a));
    let a = app.clone();
    g.on_signin_cancel(move || {
        stop_signin();
        if let Some(ui) = a.weak.upgrade() {
            Accounts::get(&ui).set_signin_open(false);
        }
    });
    let a = app.clone();
    g.on_signin_browser(move || {
        let Some(ui) = a.weak.upgrade() else { return };
        let url = Accounts::get(&ui).get_signin_url().to_string();
        if let Err(e) = system::open_url_with(&url) {
            ctx::toast(&ui, "error", "Couldn't open your browser", &format!("Go to {url} yourself. ({})", ctx::err(e)));
        }
    });

    let a = app.clone();
    g.on_switch(move |uuid| {
        let app = a.clone();
        let uuid = uuid.to_string();
        let state = app.state.clone();
        app.spawn(async move { auth::set_active_with(&state, &uuid).await }, move |ui, result| {
            let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
            match result {
                Ok(_) => changed(&app, ui),
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't switch accounts", &ctx::err(e));
                }
            }
        });
    });
    let a = app.clone();
    g.on_sign_out(move |uuid| {
        let app = a.clone();
        let uuid = uuid.to_string();
        let name = read_store(&app).into_iter().find(|e| e.uuid == uuid).map(|e| e.name).unwrap_or_default();
        let state = app.state.clone();
        app.spawn(async move { auth::logout_with(&state, &uuid).await }, move |ui, result| {
            let Some(app) = APP.with(|a| a.borrow().clone()) else { return };
            match result {
                Ok(_) => {
                    changed(&app, ui);
                    ctx::toast(ui, "success", &format!("Signed out of {name}"), "");
                }
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't sign out", &ctx::err(e));
                }
            }
        });
    });
}
