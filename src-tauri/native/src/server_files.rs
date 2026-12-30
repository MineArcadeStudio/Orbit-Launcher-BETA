//! The Files, Worlds and Backups tabs of a server, its game settings, and the file that's open in the editor (`crate::editor`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use orbit_launcher_lib::commands::hosting as host;
use orbit_launcher_lib::core::hosting::{self as core, DIFFICULTIES, GAMEMODES};
use orbit_launcher_lib::core::server_backup;
use orbit_launcher_lib::core::server_files::{self as files, Encoding, Entry, Saved, Stamp};
use orbit_launcher_lib::core::server_worlds::{self as worlds, NewWorld};
use slint::{ComponentHandle, Global, Model, ModelRc, SharedString, VecModel};

use crate::ctx::{self, App};
use crate::editor::{self, Doc, Said};
use crate::{instance_page, servers, AppWindow, FileRow, Hosting, SavedWorld, ServerWorld};

struct Open {
    id: u64,
    path: String,
    encoding: Encoding,
    stamp: Stamp,
    dirty: bool,
}

type Then = Box<dyn FnOnce(&AppWindow)>;

#[derive(Default)]
struct St {
    server: String,
    /// The folder that's shown.
    folder: String,
    rows: Rc<VecModel<FileRow>>,
    open: Option<Open>,
    next: u64,
    /// The file (or the world's folder) being renamed or deleted.
    about: String,
    /// What was asked for while there were unsaved changes.
    then: Option<Then>,
    /// (text, version) that wasn't saved, since something else had written the file.
    held: Option<(String, u64)>,
    backing_up: bool,
    /// Whose game settings are on screen: a stored world's folder, or "" for the one the server plays.
    rules_of: String,
    /// Worlds of the player's own that could be added: (name, folder).
    own_worlds: Vec<(String, PathBuf)>,
    /// The zip or folder that was picked.
    picked: Option<PathBuf>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn app() -> Arc<App> {
    APP.with(|a| a.borrow().clone()).expect("server_files::init ran")
}

fn root() -> Option<PathBuf> {
    let server = st(|s| s.server.clone());
    core::server_dir(&app().state.paths, &server).ok()
}

/// A quick look at the disk, off the window's thread, then `done` if the same server is still open.
fn disk<T: Send + 'static>(work: impl FnOnce(PathBuf) -> orbit_launcher_lib::error::Result<T> + Send + 'static, done: impl FnOnce(&AppWindow, Result<T, String>) + 'static) {
    let Some(root) = root() else { return };
    let server = st(|s| s.server.clone());
    let job = async move { tokio::task::spawn_blocking(move || work(root).map_err(ctx::err)).await.unwrap_or_else(|e| Err(ctx::err(e))) };
    app().spawn(job, move |ui, r| {
        if st(|s| s.server == server) {
            done(ui, r);
        }
    });
}

// ---------- the explorer ----------

fn when(t: Option<std::time::SystemTime>) -> String {
    t.map(|t| ctx::ago(&chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())).unwrap_or_default()
}

fn row(folder: &str, e: Entry) -> FileRow {
    FileRow {
        path: files::join(folder, &e.name).into(),
        size: if e.folder { Default::default() } else { ctx::size_label(e.size).into() },
        when: when(e.modified).into(),
        name: e.name.into(),
        folder: e.folder,
    }
}

fn crumbs(folder: &str) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(folder.split('/').filter(|p| !p.is_empty()).map(SharedString::from).collect::<Vec<_>>()))
}

/// Shows a folder. One that's gone gives way to the server's own.
fn go(ui: &AppWindow, folder: String) {
    let _ = ui;
    let f = folder.clone();
    disk(
        move |root| files::list(&root, &f),
        move |ui, r| match r {
            Ok(list) => {
                let g = Hosting::get(ui);
                let rows: Vec<FileRow> = list.into_iter().map(|e| row(&folder, e)).collect();
                let model = st(|s| {
                    s.folder = folder.clone();
                    s.rows.clone()
                });
                // the same list keeps its place on screen
                if model.iter().collect::<Vec<_>>() != rows {
                    model.set_vec(rows);
                }
                g.set_folder(folder.as_str().into());
                g.set_crumbs(crumbs(&folder));
                g.set_files_loaded(true);
            }
            Err(e) if !folder.is_empty() => {
                ctx::toast(ui, "error", "Couldn't open that folder", &e);
                go(ui, String::new());
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't read the server's files", &e);
            }
        },
    );
}

fn again(ui: &AppWindow) {
    let folder = st(|s| s.folder.clone());
    go(ui, folder);
}

/// Another server is open (or none). Unsaved changes were asked about before.
pub fn show(ui: &AppWindow, server: &str) {
    if st(|s| s.server == server) {
        return;
    }
    close_file(ui);
    st(|s| {
        s.server = server.to_string();
        s.folder.clear();
        s.rows.set_vec(vec![]);
    });
    let g = Hosting::get(ui);
    g.set_files_loaded(false);
    g.set_crumbs(Default::default());
    tab_shown(ui, g.get_tab());
}

/// Loads what a tab shows.
pub fn tab_shown(ui: &AppWindow, tab: i32) {
    if st(|s| s.server.is_empty()) {
        return;
    }
    match tab {
        1 => load_worlds(ui),
        2 => {
            again(ui);
            refresh();
        }
        4 => load_backups(ui),
        5 => {
            st(|s| s.rules_of.clear());
            load_rules(ui);
        }
        _ => {}
    }
}

/// Now and then, for what changes by itself.
pub fn look_again(ui: &AppWindow) {
    let tab = Hosting::get(ui).get_tab();
    if tab == 1 || tab == 4 {
        tab_shown(ui, tab);
    }
}

fn click(ui: &AppWindow, path: String, folder: bool) {
    if folder {
        go(ui, path);
    } else if st(|s| s.open.as_ref().is_none_or(|o| o.path != path)) {
        ask_first(ui, move |ui| open_file(ui, path));
    }
}

fn act<T: Send + 'static>(ui: &AppWindow, work: impl FnOnce(PathBuf) -> orbit_launcher_lib::error::Result<T> + Send + 'static, done: impl FnOnce(&AppWindow, T) + 'static) {
    let g = Hosting::get(ui);
    if g.get_busy() {
        return;
    }
    g.set_busy(true);
    g.set_error("".into());
    disk(work, move |ui, r| {
        let g = Hosting::get(ui);
        g.set_busy(false);
        match r {
            Ok(v) => {
                g.set_sheet("".into());
                done(ui, v);
            }
            Err(e) => g.set_error(e.into()),
        }
    });
}

fn sheet(ui: &AppWindow, name: &str) {
    let g = Hosting::get(ui);
    g.set_error("".into());
    g.set_sheet(name.into());
}

fn about(ui: &AppWindow, path: &str, what: &str) {
    st(|s| s.about = path.to_string());
    let g = Hosting::get(ui);
    let name = path.rsplit('/').next().unwrap_or("");
    g.set_file_about(name.into());
    g.set_file_name(name.into());
    sheet(ui, what);
}

/// Is this file, or something in this folder, the one in the editor?
fn holds_open(path: &str) -> bool {
    st(|s| s.open.as_ref().is_some_and(|o| o.path == path || o.path.starts_with(&format!("{path}/"))))
}

fn make(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let (name, is_folder, folder) = (g.get_file_name().trim().to_string(), g.get_file_kind() == 1, st(|s| s.folder.clone()));
    act(ui, move |root| files::make(&root, &folder, &name, is_folder), move |ui, path| {
        again(ui);
        if !is_folder {
            click(ui, path, false);
        }
    });
}

fn rename(ui: &AppWindow) {
    let (path, name) = (st(|s| s.about.clone()), Hosting::get(ui).get_file_name().trim().to_string());
    let old = path.clone();
    act(ui, move |root| files::rename(&root, &path, &name), move |ui, new| {
        // the open file goes by its new name from here on
        st(|s| {
            if let Some(o) = s.open.as_mut() {
                if o.path == old {
                    o.path = new.clone();
                } else if let Some(rest) = o.path.strip_prefix(&format!("{old}/")) {
                    o.path = format!("{new}/{rest}");
                }
            }
        });
        draw_file(ui);
        again(ui);
    });
}

fn delete(ui: &AppWindow) {
    let path = st(|s| s.about.clone());
    let gone = path.clone();
    let level = root().map(|r| core::level_name(&r)).unwrap_or_default();
    if path == level && app().state.hosting.is_running(&st(|s| s.server.clone())) {
        return Hosting::get(ui).set_error("The server is playing this world. Stop it first.".into());
    }
    act(
        ui,
        move |root| {
            let full = files::resolve(&root, &path)?;
            if path.is_empty() || !full.exists() {
                return Err(orbit_launcher_lib::error::LauncherError::msg("That isn't there any more."));
            }
            throw_away(&full).map_err(orbit_launcher_lib::error::LauncherError::msg)
        },
        move |ui, _| {
            if holds_open(&gone) {
                close_file(ui);
            }
            again(ui);
        },
    );
}

/// To the Recycle Bin. Windows asks by itself when something is too big for it.
#[cfg(windows)]
fn throw_away(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW};
    // a list of paths, so it ends in two zeros
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING).0 as u16, ..Default::default() };
    // Safety: `from` outlives the call, and the rest of the struct is empty.
    let failed = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted.as_bool() {
        Err("It wasn't deleted.".into())
    } else if failed != 0 || path.exists() {
        Err("Another program is using it. If the server is running, stop it first.".into())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn throw_away(path: &std::path::Path) -> Result<(), String> {
    let link = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?.is_symlink();
    if path.is_dir() && !link { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }.map_err(|e| e.to_string())
}

fn add_files(ui: &AppWindow) {
    let Some(dialog) = instance_page::with_parent(ui, rfd::AsyncFileDialog::new().set_title("Add files to the server")) else { return };
    let (server, folder) = st(|s| (s.server.clone(), s.folder.clone()));
    app().spawn(async move { dialog.pick_files().await.unwrap_or_default().iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>() }, move |ui, picked| {
        if picked.is_empty() || st(|s| s.server != server) {
            return;
        }
        ctx::progress(ui, "Copying files", -1.0);
        disk(move |root| files::bring_in(&root, &folder, &picked), |ui, r| {
            ctx::progress(ui, "", -1.0);
            match r {
                Ok((n, left)) => {
                    if n > 0 {
                        ctx::toast(ui, "success", &if n == 1 { "Added 1 file".to_string() } else { format!("Added {n} files") }, "");
                    }
                    if !left.is_empty() {
                        ctx::toast(ui, "error", "Some are already here", &format!("{} stayed as it was. Delete or rename it first.", left.join(", ")));
                    }
                }
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't add those files", &e);
                }
            }
            again(ui);
        });
    });
}

// ---------- the open file ----------

fn draw_file(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let (path, dirty) = st(|s| s.open.as_ref().map(|o| (o.path.clone(), o.dirty)).unwrap_or_default());
    g.set_open_name(path.rsplit('/').next().unwrap_or("").into());
    g.set_open_path(path.as_str().into());
    g.set_open_dirty(dirty);
}

fn cant_show(ui: &AppWindow, path: &str, title: &str, why: &str) {
    let Some(full) = root().and_then(|r| files::resolve(&r, path).ok()) else { return };
    let reveal: Rc<dyn Fn(&AppWindow)> = Rc::new(move |_| instance_page::reveal(&app(), full.to_string_lossy().to_string()));
    ctx::toast_with(ui, "info", title, why, "Show in folder", Some(reveal));
}

fn open_file(ui: &AppWindow, path: String) {
    let _ = ui;
    let p = path.clone();
    disk(
        move |root| files::read(&root, &p),
        move |ui, r| {
            let name = path.rsplit('/').next().unwrap_or("").to_string();
            let t = match r {
                Ok(t) => t,
                Err(e) => return cant_show(ui, &path, &name, &e),
            };
            let id = st(|s| {
                s.next += 1;
                s.open = Some(Open { id: s.next, path: path.clone(), encoding: t.encoding, stamp: t.stamp, dirty: false });
                s.held = None;
                s.next
            });
            let g = Hosting::get(ui);
            g.set_open_ready(false);
            g.set_open_note("".into());
            draw_file(ui);
            // a log is being written, so it can only be read
            let log = name.to_lowercase().ends_with(".log");
            g.set_open_locked(log);
            let doc = Doc { id, name: &name, text: &t.text, read_only: log, at_end: log };
            if let Err(why) = editor::open(ui, &app().state.paths.root, doc, said) {
                log::warn!("editor: {why}");
                close_file(ui);
                cant_show(ui, &path, "Couldn't open the editor", &why);
            }
        },
    );
}

/// The open file follows what the server writes to it, as long as nothing in it was changed here.
fn refresh() {
    let Some((id, path, stamp)) = st(|s| s.open.as_ref().filter(|o| !o.dirty).map(|o| (o.id, o.path.clone(), o.stamp))) else { return };
    disk(
        move |root| files::news(&root, &path, stamp),
        move |_, r| {
            // gone or unreadable: what's on screen stays, and saving it asks
            let Ok(Some(t)) = r else { return };
            let still = st(|s| match s.open.as_mut() {
                Some(o) if o.id == id && !o.dirty && o.stamp == stamp => {
                    (o.stamp, o.encoding) = (t.stamp, t.encoding);
                    true
                }
                _ => false,
            });
            if still {
                editor::refresh(id, &t.text);
            }
        },
    );
}

fn close_file(ui: &AppWindow) {
    if st(|s| {
        s.held = None;
        s.open.take()
    })
    .is_some()
    {
        editor::close();
    }
    draw_file(ui);
}

fn is_open(id: u64) -> bool {
    st(|s| s.open.as_ref().is_some_and(|o| o.id == id))
}

fn said(ui: &AppWindow, said: Said) {
    match said {
        Said::Ready => {}
        Said::Open(id) => {
            if is_open(id) {
                Hosting::get(ui).set_open_ready(true);
            }
        }
        Said::Dirty(id, dirty) => {
            if is_open(id) {
                st(|s| {
                    if let Some(o) = s.open.as_mut() {
                        o.dirty = dirty;
                    }
                });
                if dirty {
                    Hosting::get(ui).set_open_note("".into());
                }
                draw_file(ui);
            }
        }
        Said::Save { file, version, text } => {
            if is_open(file) {
                write(ui, text, version, false);
            }
        }
    }
}

/// `anyway`: even over what something else wrote there meanwhile.
fn write(ui: &AppWindow, text: String, version: u64, anyway: bool) {
    let Some((id, path, encoding, stamp)) = st(|s| s.open.as_ref().map(|o| (o.id, o.path.clone(), o.encoding, o.stamp))) else { return };
    let _ = ui;
    let kept = text.clone();
    disk(
        move |root| files::write(&root, &path, &text, encoding, (!anyway).then_some(stamp)),
        move |ui, r| {
            if !is_open(id) {
                return;
            }
            let g = Hosting::get(ui);
            g.set_busy(false);
            match r {
                Ok(Saved::Yes(stamp)) => {
                    st(|s| {
                        s.held = None;
                        if let Some(o) = s.open.as_mut() {
                            o.stamp = stamp;
                        }
                    });
                    editor::saved(id, version);
                    let running = app().state.hosting.is_running(&st(|s| s.server.clone()));
                    g.set_open_note(if running { "Saved. Most files are used after a restart." } else { "Saved" }.into());
                    if g.get_sheet() == "unsaved" || g.get_sheet() == "changed" {
                        g.set_sheet("".into());
                    }
                    again(ui);
                    if let Some(then) = st(|s| s.then.take()) {
                        // what was asked for before saving; the changes are on disk now
                        st(|s| {
                            if let Some(o) = s.open.as_mut() {
                                o.dirty = false;
                            }
                        });
                        then(ui);
                    }
                }
                Ok(Saved::Changed) => {
                    st(|s| s.held = Some((kept, version)));
                    sheet(ui, "changed");
                }
                Err(e) if !g.get_sheet().is_empty() => g.set_error(e.into()),
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't save the file", &e);
                }
            }
        },
    );
}

pub fn unsaved() -> bool {
    st(|s| s.open.as_ref().is_some_and(|o| o.dirty))
}

/// Does it now, or once the player has said what to do with unsaved changes.
pub fn ask_first(ui: &AppWindow, then: impl FnOnce(&AppWindow) + 'static) {
    if !unsaved() {
        return then(ui);
    }
    st(|s| s.then = Some(Box::new(then)));
    sheet(ui, "unsaved");
}

/// The sheet was closed: nothing that waited for it happens.
pub fn sheet_closed() {
    let world = st(|s| {
        s.then = None;
        s.held = None;
        s.rules_of.clear();
        !s.server.is_empty()
    });
    if world {
        APP.with(|a| a.borrow().as_ref().and_then(|a| a.weak.upgrade())).iter().for_each(look_again);
    }
}

// ---------- backups ----------

fn load_backups(ui: &AppWindow) {
    let _ = ui;
    disk(
        |root| Ok(server_backup::list(&root).into_iter().map(|b| (worlds::name_of(&root, &b.world), b)).collect::<Vec<_>>()),
        |ui, r| {
            let rows = r.unwrap_or_default().into_iter().map(|(world, b)| SavedWorld {
                when: b.created.as_deref().map(ctx::ago).unwrap_or_default().into(),
                sub: format!("{world}, {}", ctx::size_label(b.size)).into(),
                name: b.name.into(),
            });
            let g = Hosting::get(ui);
            g.set_backups(ModelRc::new(VecModel::from(rows.collect::<Vec<_>>())));
            g.set_backing_up(st(|s| s.backing_up));
        },
    );
}

fn back_up(ui: &AppWindow) {
    if st(|s| std::mem::replace(&mut s.backing_up, true)) {
        return;
    }
    Hosting::get(ui).set_backing_up(true);
    let a = app();
    let a2 = a.clone();
    let server = st(|s| s.server.clone());
    let name = server.clone();
    a.spawn(async move { host::hosting_back_up_with(&a2.state, &server).await.map_err(ctx::err) }, move |ui, r| {
        st(|s| s.backing_up = false);
        Hosting::get(ui).set_backing_up(false);
        match r {
            Ok(b) => ctx::toast(ui, "success", &format!("{name} is backed up"), &ctx::size_label(b.size)),
            Err(e) => ctx::toast(ui, "error", "Couldn't back it up", &e),
        };
        tab_shown(ui, Hosting::get(ui).get_tab());
    });
}

fn restore(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let (server, file) = (st(|s| s.server.clone()), g.get_file_about().to_string());
    let a = app();
    servers::act(ui, async move { host::hosting_restore_with(&a.state, &server, &file).await }, |ui, safety| {
        let body = if safety.is_some() { "The world it replaced is in your backups now." } else { "" };
        ctx::toast(ui, "success", "The world is back", body);
        load_backups(ui);
    });
}

// ---------- its worlds ----------

fn load_worlds(ui: &AppWindow) {
    let _ = ui;
    let Ok(server) = core::load(&app().state.paths, &st(|s| s.server.clone())) else { return };
    disk(
        move |root| worlds::list(&root, &server),
        |ui, r| {
            let list = match r {
                Ok(list) => list,
                Err(e) => return log::warn!("hosting: worlds: {e}"),
            };
            let word = |s: &str| s[..1].to_uppercase() + &s[1..];
            let rows: Vec<ServerWorld> = list
                .into_iter()
                .map(|w| {
                    let when = if !w.made {
                        "new".to_string()
                    } else {
                        format!("{}, played {}", ctx::size_label(w.size), w.played.as_deref().map(ctx::ago).unwrap_or_default())
                    };
                    ServerWorld { sub: format!("{}, {}, {when}", word(&w.gamemode), w.difficulty).into(), folder: w.folder.into(), name: w.name.into(), active: w.active }
                })
                .collect();
            let g = Hosting::get(ui);
            if g.get_worlds().iter().collect::<Vec<_>>() != rows {
                g.set_worlds(ModelRc::new(VecModel::from(rows)));
            }
        },
    );
}

fn world_name(ui: &AppWindow, folder: &str) -> SharedString {
    Hosting::get(ui).get_worlds().iter().find(|w| w.folder == folder).map(|w| w.name).unwrap_or_else(|| folder.into())
}

fn swap_world(ui: &AppWindow, folder: String) {
    let g = Hosting::get(ui);
    if !g.get_swapping().is_empty() {
        return;
    }
    let name = world_name(ui, &folder);
    g.set_swapping(folder.as_str().into());
    let server = st(|s| s.server.clone());
    let running = app().state.hosting.is_running(&server);
    let (a, a2) = (app(), app());
    a.spawn(async move { host::hosting_swap_with(&a2.host, &a2.state, &server, &folder).await.map_err(ctx::err) }, move |ui, r| {
        Hosting::get(ui).set_swapping("".into());
        ctx::progress(ui, "", -1.0);
        match r {
            Ok(()) if running => ctx::toast(ui, "success", &format!("Swapped to {name}"), "The server is starting with it."),
            Ok(()) => ctx::toast(ui, "success", &format!("{name} is ready"), "The server plays it when you press Start."),
            Err(e) => ctx::toast(ui, "error", "Couldn't swap worlds", &e),
        };
        servers::redraw(ui);
        tab_shown(ui, Hosting::get(ui).get_tab());
    });
}

fn about_world(ui: &AppWindow, folder: &str, what: &str) {
    st(|s| s.about = folder.to_string());
    let g = Hosting::get(ui);
    let name = world_name(ui, folder);
    g.set_file_about(name.clone());
    g.set_file_name(name);
    sheet(ui, what);
}

fn set_up_world(ui: &AppWindow, folder: &str) {
    let active = Hosting::get(ui).get_worlds().iter().any(|w| w.active && w.folder == folder);
    st(|s| s.rules_of = if active { String::new() } else { folder.to_string() });
    load_rules(ui);
    // 1: the one that may be running
    Hosting::get(ui).set_file_kind(active as i32);
    about_world(ui, folder, "world");
}

fn delete_world(ui: &AppWindow) {
    let folder = st(|s| s.about.clone());
    let gone = folder.clone();
    act(
        ui,
        move |root| {
            for part in worlds::to_delete(&root, &folder)? {
                throw_away(&part).map_err(orbit_launcher_lib::error::LauncherError::msg)?;
            }
            worlds::forget(&root, &folder)
        },
        move |ui, _| {
            if holds_open(&gone) {
                close_file(ui);
            }
            load_worlds(ui);
        },
    );
}

fn open_add_world(ui: &AppWindow) {
    let g = Hosting::get(ui);
    g.set_world_from(0);
    g.set_world_name("".into());
    g.set_world_seed("".into());
    g.set_world_type(0);
    g.set_world_mode(0);
    g.set_world_difficulty(2);
    g.set_world_file("".into());
    g.set_own_worlds_loaded(false);
    st(|s| s.picked = None);
    sheet(ui, "add-world");
    let (a, a2) = (app(), app());
    a.spawn(async move { crate::lobby::worlds_of_mine(&a2.state).await }, |ui, list| {
        let g = Hosting::get(ui);
        g.set_own_worlds(ModelRc::new(VecModel::from(list.iter().map(|(name, instance, _)| SharedString::from(format!("{name} ({instance})"))).collect::<Vec<_>>())));
        g.set_own_world(0);
        g.set_own_worlds_loaded(true);
        st(|s| s.own_worlds = list.into_iter().map(|(name, _, dir)| (name, dir)).collect());
    });
}

fn pick_world(ui: &AppWindow, folder: bool) {
    let dialog = rfd::AsyncFileDialog::new().set_title("Choose a world");
    let dialog = if folder { dialog } else { dialog.add_filter("Zip", &["zip"]) };
    let Some(dialog) = instance_page::with_parent(ui, dialog) else { return };
    app().spawn(async move { if folder { dialog.pick_folder().await } else { dialog.pick_file().await }.map(|f| f.path().to_path_buf()) }, |ui, picked| {
        let Some(picked) = picked else { return };
        let g = Hosting::get(ui);
        g.set_error("".into());
        g.set_world_file(picked.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
        st(|s| s.picked = Some(picked));
    });
}

fn add_world(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let Ok(server) = core::load(&app().state.paths, &st(|s| s.server.clone())) else { return };
    let name = g.get_world_name().to_string();
    let from = match g.get_world_from() {
        1 => st(|s| s.own_worlds.get(g.get_own_world().max(0) as usize).cloned()),
        2 => st(|s| s.picked.clone()).map(|p| (String::new(), p)),
        _ => None,
    };
    let word = |all: [&str; 4], i: i32| all[i.clamp(0, 3) as usize].to_string();
    let new = NewWorld {
        name: name.clone(),
        seed: g.get_world_seed().into(),
        kind: g.get_world_type().max(0) as usize,
        gamemode: word(GAMEMODES, g.get_world_mode()),
        difficulty: word(DIFFICULTIES, g.get_world_difficulty()),
    };
    act(
        ui,
        move |root| match from {
            Some((own, path)) => worlds::bring_in(&root, &server, if name.trim().is_empty() { &own } else { &name }, &path),
            None => worlds::add(&root, &server, new),
        }
        .map(|folder| worlds::name_of(&root, &folder)),
        |ui, name| {
            ctx::toast(ui, "success", &format!("{name} is stored"), "Swap to it whenever you like.");
            load_worlds(ui);
        },
    );
}

// ---------- game settings ----------

fn load_rules(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let r = match core::rules(&app().state.paths, &st(|s| s.server.clone()), &st(|s| s.rules_of.clone())) {
        Ok(r) => r,
        Err(e) => return log::warn!("hosting: {e}"),
    };
    let at = |all: [&str; 4], v: &str| all.iter().position(|a| *a == v).unwrap_or(0) as i32;
    // not while it's being typed in
    if g.get_motd() != r.motd {
        g.set_motd(r.motd.into());
    }
    g.set_max_players(r.max_players as f32);
    g.set_view_distance(r.view_distance as f32);
    g.set_gamemode(at(GAMEMODES, &r.gamemode));
    g.set_difficulty(at(DIFFICULTIES, &r.difficulty));
    g.set_allow_flight(r.allow_flight);
    g.set_has_pvp(r.pvp.is_some());
    g.set_pvp(r.pvp.unwrap_or(true));
}

fn set_rule(ui: &AppWindow, key: &str, value: &str) {
    let value: String = match key {
        "gamemode" => GAMEMODES[value.parse::<usize>().unwrap_or(0).min(3)].into(),
        "difficulty" => DIFFICULTIES[value.parse::<usize>().unwrap_or(0).min(3)].into(),
        "motd" => value.chars().take(120).collect(),
        _ => value.into(),
    };
    if let Err(e) = core::set_rule(&app().state.paths, &st(|s| s.server.clone()), &st(|s| s.rules_of.clone()), key, &value) {
        ctx::toast(ui, "error", "Couldn't save that", &ctx::err(e));
    }
}

pub fn init(a: &Arc<App>, ui: &AppWindow) {
    APP.with(|x| *x.borrow_mut() = Some(a.clone()));
    let g = Hosting::get(ui);
    g.set_files(ModelRc::from(st(|s| s.rows.clone())));
    g.set_has_bin(cfg!(windows));

    macro_rules! on {
        ($set:ident, |$ui:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$set(move |$($arg),*| {
                if let Some(up) = weak.upgrade() {
                    let $ui = &up;
                    $body
                }
            });
        }};
    }
    on!(on_tab_shown, |ui, tab| tab_shown(ui, tab));
    on!(on_file_click, |ui, path, folder| click(ui, path.into(), folder));
    on!(on_go_crumb, |ui, i| {
        let folder = st(|s| s.folder.clone());
        go(ui, folder.split('/').take((i + 1).max(0) as usize).collect::<Vec<_>>().join("/"));
    });
    on!(on_new_file, |ui| {
        let g = Hosting::get(ui);
        g.set_file_name("".into());
        g.set_file_kind(0);
        sheet(ui, "new-file");
    });
    on!(on_make_file, |ui| make(ui));
    on!(on_add_files, |ui| add_files(ui));
    on!(on_ask_rename, |ui, path| about(ui, &path, "rename-file"));
    on!(on_ask_delete, |ui, path| about(ui, &path, "delete-file"));
    on!(on_rename_file, |ui| rename(ui));
    on!(on_delete_file, |ui| delete(ui));
    on!(on_open_folder, |_ui| {
        let (folder, root) = (st(|s| s.folder.clone()), root());
        if let Some(dir) = root.and_then(|r| files::resolve(&r, &folder).ok()) {
            instance_page::reveal(&app(), dir.to_string_lossy().to_string());
        }
    });
    on!(on_save_file, |_ui| {
        editor::save();
        editor::focus();
    });
    on!(on_close_file, |ui| ask_first(ui, close_file));
    g.on_place_editor(editor::place);
    // the "unsaved" sheet
    on!(on_save_first, |ui| {
        Hosting::get(ui).set_busy(true);
        Hosting::get(ui).set_error("".into());
        editor::save();
    });
    on!(on_drop_changes, |ui| {
        Hosting::get(ui).set_sheet("".into());
        let then = st(|s| s.then.take());
        close_file(ui);
        if let Some(then) = then {
            then(ui);
        }
    });
    // the "changed" sheet
    on!(on_keep_mine, |ui| {
        if let Some((text, version)) = st(|s| s.held.take()) {
            Hosting::get(ui).set_busy(true);
            write(ui, text, version, true);
        }
    });
    on!(on_take_theirs, |ui| {
        Hosting::get(ui).set_sheet("".into());
        sheet_closed();
        if let Some(path) = st(|s| s.open.as_ref().map(|o| o.path.clone())) {
            open_file(ui, path);
        }
    });
    on!(on_back_up, |ui| back_up(ui));
    on!(on_ask_restore, |ui, name, when| {
        let g = Hosting::get(ui);
        g.set_file_about(name);
        g.set_file_when(when);
        sheet(ui, "restore");
    });
    on!(on_ask_drop_backup, |ui, name, when| {
        let g = Hosting::get(ui);
        g.set_file_about(name);
        g.set_file_when(when);
        sheet(ui, "drop-backup");
    });
    on!(on_restore, |ui| restore(ui));
    on!(on_drop_backup, |ui| {
        let file = Hosting::get(ui).get_file_about().to_string();
        act(ui, move |root| server_backup::remove(&root, &file), |ui, _| load_backups(ui));
    });
    on!(on_swap_world, |ui, folder| swap_world(ui, folder.into()));
    on!(on_open_add_world, |ui| open_add_world(ui));
    on!(on_add_world, |ui| add_world(ui));
    on!(on_pick_world, |ui, folder| pick_world(ui, folder));
    on!(on_set_up_world, |ui, folder| set_up_world(ui, &folder));
    on!(on_ask_rename_world, |ui, folder| about_world(ui, &folder, "rename-world"));
    on!(on_ask_delete_world, |ui, folder| about_world(ui, &folder, "delete-world"));
    on!(on_rename_world, |ui| {
        let (folder, name) = (st(|s| s.about.clone()), Hosting::get(ui).get_file_name().to_string());
        act(ui, move |root| worlds::rename(&root, &folder, &name), |ui, _| load_worlds(ui));
    });
    on!(on_delete_world, |ui| delete_world(ui));
    on!(on_set_rule, |ui, key, value| set_rule(ui, &key, &value));

    // what the server writes shows up while the Files tab is on screen
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(2), move || {
        if let Some(ui) = weak.upgrade() {
            if !Hosting::get(&ui).get_covered() && Hosting::get(&ui).get_tab() == 2 && ui.window().is_visible() && !ui.window().is_minimized() {
                tab_shown(&ui, 2);
            }
        }
    });
    std::mem::forget(timer);

    // Debug builds: ORBIT_EDITOR_JS=<file> runs the script in that file in the editor and deletes it, whenever it's there.
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("ORBIT_EDITOR_JS").map(PathBuf::from) {
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
            if let Ok(js) = std::fs::read_to_string(&file) {
                let _ = std::fs::remove_file(&file);
                editor::test_script(&js);
            }
        });
        std::mem::forget(timer);
    }
}
