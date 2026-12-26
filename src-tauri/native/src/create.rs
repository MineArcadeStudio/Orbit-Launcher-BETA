//! New instances and imports: the New instance sheet (version, loader, look, memory) and the
//! Import sheet (other launchers' instances, or a modpack file).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use orbit_launcher_lib::commands::import::{self as imp, ImportRequest};
use orbit_launcher_lib::commands::instance::{self as inst, CreateInstanceArgs};
use orbit_launcher_lib::commands::{modrinth as mr, versions};
use orbit_launcher_lib::core::import::ImportCandidate;
use orbit_launcher_lib::core::instance::LoaderKind;
use slint::{ComponentHandle, Global, Image, Model, ModelRc, SharedString, VecModel};

use crate::ctx::{self, ago, loader_label, size_label, App};
use crate::{launchers, lobby, AppWindow, Create, ImportRow, LauncherCard, Nav};

/// The loader Segmented, in order.
const LOADERS: [LoaderKind; 5] = [LoaderKind::Vanilla, LoaderKind::Fabric, LoaderKind::Forge, LoaderKind::NeoForge, LoaderKind::Quilt];

#[derive(Default)]
struct St {
    versions: Vec<String>,
    latest: Option<String>,
    loader_versions: Vec<String>,
    lv_gen: u64,
    candidates: Vec<ImportCandidate>,
    checked: Vec<bool>,
    /// The launchers installed here, by name, with their icons.
    installed: Vec<(String, Option<Image>)>,
    pack_path: Option<PathBuf>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn strings(list: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Opens a native file or folder picker over the window; `done` gets the chosen path.
fn pick(app: &Arc<App>, ui: &AppWindow, folder: bool, title: &str, done: impl FnOnce(&AppWindow, Option<PathBuf>) + 'static) {
    use slint::winit_030::WinitWindowAccessor;
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    if !folder {
        dialog = dialog.add_filter("Modpacks", &["mrpack", "zip"]);
    }
    let mut slot = Some(dialog);
    ui.window().with_winit_window(|w| {
        if let Some(d) = slot.take() {
            slot = Some(d.set_parent(w));
        }
    });
    let Some(dialog) = slot else { return };
    app.spawn(
        async move {
            let handle = if folder { dialog.pick_folder().await } else { dialog.pick_file().await };
            handle.map(|h| h.path().to_path_buf())
        },
        done,
    );
}

// ---------------------------------------------------------------------------
// New instance

fn open_new(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    c.set_name("".into());
    c.set_loader(0);
    c.set_error("".into());
    c.set_busy(false);
    let (memory, snapshots) = app.block(async {
        let s = app.state.settings.read().await;
        (s.default_memory_max, s.show_snapshots)
    });
    let top = (crate::total_memory_mb().min(32768) / 512 * 512).max(2048) as f32;
    c.set_memory_top(top);
    c.set_memory((memory as f32).clamp(1024.0, top));
    c.set_snapshots(snapshots);
    c.set_new_open(true);
    load_versions(app, ui);
}

fn name_placeholder(ui: &AppWindow) {
    let c = Create::get(ui);
    let gv = st(|s| s.versions.get(c.get_version().max(0) as usize).cloned()).unwrap_or_default();
    let loader = LOADERS[c.get_loader().clamp(0, 4) as usize];
    c.set_name_placeholder(default_name(loader, &gv).into());
}

fn default_name(loader: LoaderKind, gv: &str) -> String {
    if loader == LoaderKind::Vanilla {
        format!("Minecraft {gv}")
    } else {
        format!("{} {gv}", loader_label(loader.as_str()))
    }
}

fn load_versions(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    let snapshots = c.get_snapshots();
    let previous = st(|s| s.versions.get(c.get_version().max(0) as usize).cloned());
    c.set_versions_state("loading".into());
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { versions::versions_list_with(&app2.state, snapshots).await }, move |ui, result| {
        let c = Create::get(ui);
        match result {
            Ok(list) => {
                let labels: Vec<String> = list
                    .iter()
                    .map(|v| {
                        if v.latest_release {
                            format!("{} · latest", v.id)
                        } else if v.version_type != "release" {
                            format!("{} ({})", v.id, v.version_type.replace('_', " "))
                        } else {
                            v.id.clone()
                        }
                    })
                    .collect();
                let ids: Vec<String> = list.iter().map(|v| v.id.clone()).collect();
                let latest = list.iter().find(|v| v.latest_release).map(|v| v.id.clone());
                let index = previous
                    .and_then(|p| ids.iter().position(|i| *i == p))
                    .or_else(|| latest.as_ref().and_then(|l| ids.iter().position(|i| i == l)))
                    .unwrap_or(0);
                st(|s| {
                    s.versions = ids;
                    s.latest = latest;
                });
                c.set_versions(strings(labels));
                c.set_version(index as i32);
                c.set_versions_state(if list.is_empty() { "error" } else { "ok" }.into());
                name_placeholder(ui);
                load_loader_versions(&app3, ui);
            }
            Err(e) => {
                c.set_versions_state("error".into());
                c.set_error(format!("Couldn't load the version list. {}", ctx::err(&e)).into());
            }
        }
    });
}

fn load_loader_versions(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    name_placeholder(ui);
    let loader = LOADERS[c.get_loader().clamp(0, 4) as usize];
    let Some(gv) = st(|s| s.versions.get(c.get_version().max(0) as usize).cloned()) else { return };
    let gen = st(|s| {
        s.lv_gen += 1;
        s.loader_versions.clear();
        s.lv_gen
    });
    if loader == LoaderKind::Vanilla {
        c.set_lv_state("ok".into());
        return;
    }
    c.set_lv_state("loading".into());
    let app2 = app.clone();
    app.spawn(async move { versions::loader_versions_with(&app2.state, loader.as_str().to_string(), gv).await }, move |ui, result| {
        if st(|s| s.lv_gen) != gen {
            return;
        }
        let c = Create::get(ui);
        match result {
            Ok(list) if list.is_empty() => c.set_lv_state("none".into()),
            Ok(list) => {
                let index = list.iter().position(|v| v.stable).unwrap_or(0);
                c.set_loader_versions(strings(list.iter().map(|v| if v.stable { format!("{} · stable", v.version) } else { v.version.clone() })));
                c.set_loader_version(index as i32);
                st(|s| s.loader_versions = list.into_iter().map(|v| v.version).collect());
                c.set_lv_state("ok".into());
            }
            Err(_) => c.set_lv_state("error".into()),
        }
    });
}

fn create(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    let Some(gv) = st(|s| s.versions.get(c.get_version().max(0) as usize).cloned()) else { return };
    let loader = LOADERS[c.get_loader().clamp(0, 4) as usize];
    let loader_version = if loader == LoaderKind::Vanilla { None } else { st(|s| s.loader_versions.get(c.get_loader_version().max(0) as usize).cloned()) };
    if loader != LoaderKind::Vanilla && loader_version.is_none() {
        return;
    }
    let typed = c.get_name().trim().to_string();
    let name = if typed.is_empty() { default_name(loader, &gv) } else { typed };
    let memory = ((c.get_memory() / 512.0).round() * 512.0) as u32;
    c.set_busy(true);
    c.set_error("".into());
    let args = CreateInstanceArgs { name, game_version: gv, loader, loader_version, icon: None, group: None, tags: vec![], install_loader: loader != LoaderKind::Vanilla };
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(
        async move {
            let mut created = inst::instance_create_with(&app2.host, &app2.state, args).await?;
            if created.settings.memory_max != memory {
                created.settings.memory_max = memory;
                created.settings.memory_min = created.settings.memory_min.min(memory);
                created = inst::instance_update_with(&app2.state, created).await?;
            }
            Ok::<_, orbit_launcher_lib::error::LauncherError>(created)
        },
        move |ui, result| {
            let c = Create::get(ui);
            c.set_busy(false);
            match result {
                Ok(instance) => {
                    c.set_new_open(false);
                    lobby::refresh();
                    lobby::select_id(&app3, &instance.id);
                    let id = instance.id.clone();
                    ctx::toast_with(ui, "success", &format!("Created {}", instance.name), "It's selected on the Play page.", "Open instance", Some(Rc::new(move |ui: &AppWindow| Nav::get(ui).invoke_open_instance(id.clone().into()))));
                }
                Err(e) => c.set_error(ctx::err(&e).into()),
            }
        },
    );
}

// ---------------------------------------------------------------------------
// Import from another launcher

fn can_import(c: &ImportCandidate) -> bool {
    c.game_version.as_deref().is_some_and(|g| !g.is_empty())
}

fn source_sub(c: &ImportCandidate) -> (String, bool) {
    let mut parts = Vec::new();
    let ok = c.game_version.as_deref().is_some_and(|g| !g.is_empty());
    if ok {
        let loader = c.loader.map(|l| loader_label(l.as_str())).unwrap_or_else(|| "Vanilla".into());
        parts.push(format!("{loader} {}", c.game_version.clone().unwrap_or_default()));
    } else {
        parts.push("Minecraft version unknown, so it can't be imported".into());
    }
    if c.mods > 0 {
        parts.push(plural(c.mods, "mod", "mods"));
    }
    parts.push(size_label(c.size));
    if let Some(ms) = c.modified {
        if let Some(when) = chrono::DateTime::from_timestamp_millis(ms) {
            parts.push(format!("changed {}", ago(&when.to_rfc3339())));
        }
    }
    (parts.join(" · "), ok)
}

/// Rows grouped by launcher, in the order each launcher was first found.
fn draw_rows(ui: &AppWindow) {
    let c = Create::get(ui);
    let (rows, picked, cards) = st(|s| {
        let mut order: Vec<String> = Vec::new();
        for cand in &s.candidates {
            if !order.contains(&cand.source) {
                order.push(cand.source.clone());
            }
        }
        let mut rows = Vec::new();
        let mut index = Vec::new();
        for group in &order {
            let mut first = true;
            let icon = s.installed.iter().find(|(name, _)| name == group).and_then(|(_, icon)| icon.clone());
            for (i, cand) in s.candidates.iter().enumerate().filter(|(_, c)| &c.source == group) {
                let (sub, ok) = source_sub(cand);
                rows.push(ImportRow { id: cand.id.clone().into(), name: cand.name.clone().into(), sub: sub.into(), group: group.clone().into(), checked: s.checked[i] && ok, ok, first, has_icon: icon.is_some(), icon: icon.clone().unwrap_or_default() });
                index.push(i);
                first = false;
            }
        }
        let picked = s.checked.iter().zip(&s.candidates).filter(|(on, c)| **on && c.game_version.as_deref().is_some_and(|g| !g.is_empty())).count();
        let cards: Vec<LauncherCard> = s
            .installed
            .iter()
            .map(|(name, icon)| {
                let theirs: Vec<(&ImportCandidate, bool)> = s.candidates.iter().zip(s.checked.iter().copied()).filter(|(c, _)| &c.source == name && can_import(c)).collect();
                let sub = if theirs.is_empty() {
                    "Nothing to import".to_string()
                } else {
                    format!("{} · {}", plural(theirs.len(), "instance", "instances"), size_label(theirs.iter().map(|(c, _)| c.size).sum()))
                };
                LauncherCard {
                    name: name.into(),
                    sub: sub.into(),
                    count: theirs.len() as i32,
                    checked: !theirs.is_empty() && theirs.iter().all(|(_, on)| *on),
                    has_icon: icon.is_some(),
                    icon: icon.clone().unwrap_or_default(),
                }
            })
            .collect();
        (rows, picked, cards)
    });
    c.set_launchers(ModelRc::new(VecModel::from(cards)));
    c.set_rows(ModelRc::new(VecModel::from(rows)));
    c.set_picked(picked as i32);
}

fn absorb(found: Vec<ImportCandidate>) -> usize {
    st(|s| {
        let mut added = 0;
        for cand in found {
            if s.candidates.iter().any(|c| c.id == cand.id || c.path == cand.path) {
                continue;
            }
            let ok = cand.game_version.as_deref().is_some_and(|g| !g.is_empty());
            s.candidates.push(cand);
            s.checked.push(ok);
            added += 1;
        }
        added
    })
}

fn open_import(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    c.set_import_open(true);
    c.set_import_tab(0);
    c.set_importing(false);
    c.set_pack_state("".into());
    c.set_pack_path("".into());
    c.set_pack_error("".into());
    st(|s| s.pack_path = None);
    find_launchers(app, ui, true, |_| {});
}

/// Looks in the launchers installed on this PC. `pick`: start with everything ticked.
pub fn find_launchers(app: &Arc<App>, ui: &AppWindow, pick: bool, done: impl FnOnce(&AppWindow) + 'static) {
    let c = Create::get(ui);
    st(|s| {
        s.candidates.clear();
        s.checked.clear();
        s.installed.clear();
    });
    draw_rows(ui);
    c.set_scanning(true);
    c.set_scan_note("".into());
    let app2 = app.clone();
    let look = async move {
        let found = tokio::task::spawn_blocking(launchers::installed).await.unwrap_or_default();
        let kinds = found.iter().map(|i| i.kind).collect();
        imp::import_scan_only_with(&app2.state, kinds).await.map(|scan| (found, scan))
    };
    app.spawn(look, move |ui, result| {
        let c = Create::get(ui);
        c.set_scanning(false);
        match result {
            Ok((found, scan)) => {
                let empty: Vec<&str> = found.iter().map(|i| i.kind.label()).filter(|l| !scan.candidates.iter().any(|c| c.source == *l)).collect();
                c.set_scan_note(if empty.is_empty() { String::new() } else { format!("Nothing in {}", empty.join(", ")) }.into());
                st(|s| s.installed = found.into_iter().map(|i| (i.kind.label().to_string(), i.icon.map(Image::from_rgba8))).collect());
                absorb(scan.candidates);
                if !pick {
                    st(|s| s.checked.fill(false));
                }
                draw_rows(ui);
                done(ui);
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't look for other launchers", &ctx::err(&e));
            }
        }
    });
}

/// The row at `i` as shown (grouped) back to its candidate index.
fn candidate_index(ui: &AppWindow, i: usize) -> Option<usize> {
    let row = Create::get(ui).get_rows().row_data(i)?;
    st(|s| s.candidates.iter().position(|c| c.id == row.id.as_str()))
}

fn run_import(app: &Arc<App>, ui: &AppWindow) {
    let requests: Vec<ImportRequest> = st(|s| {
        s.candidates
            .iter()
            .zip(&s.checked)
            .filter(|(c, on)| **on && c.game_version.as_deref().is_some_and(|g| !g.is_empty()))
            .map(|(c, _)| ImportRequest {
                source: c.kind,
                name: c.name.clone(),
                path: c.path.clone(),
                game_version: c.game_version.clone().unwrap_or_default(),
                loader: c.loader.unwrap_or(LoaderKind::Vanilla),
                loader_version: c.loader_version.clone(),
                icon: c.icon.clone(),
            })
            .collect()
    });
    if requests.is_empty() {
        return;
    }
    let c = Create::get(ui);
    c.set_importing(true);
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { imp::import_instances_with(&app2.host, &app2.state, requests).await }, move |ui, result| {
        let c = Create::get(ui);
        c.set_importing(false);
        match result {
            Ok(outcome) => {
                if !outcome.imported.is_empty() {
                    lobby::refresh();
                    if let Some(first) = outcome.imported.first() {
                        lobby::select_id(&app3, &first.id);
                    }
                    ctx::toast(ui, "success", &format!("Imported {}", plural(outcome.imported.len(), "instance", "instances")), "Your original files weren't changed.");
                }
                for f in &outcome.failed {
                    ctx::toast(ui, "error", &format!("Couldn't import {}", f.name), &ctx::err(&f.error));
                }
                if outcome.failed.is_empty() && !outcome.imported.is_empty() {
                    c.set_import_open(false);
                } else {
                    // Take the imported ones off the list.
                    let done: Vec<String> = outcome.imported.iter().map(|i| i.name.clone()).collect();
                    st(|s| {
                        let keep: Vec<bool> = s.candidates.iter().map(|c| !done.contains(&c.name)).collect();
                        let mut k = keep.iter();
                        s.candidates.retain(|_| *k.next().unwrap_or(&true));
                        let mut k = keep.iter();
                        s.checked.retain(|_| *k.next().unwrap_or(&true));
                    });
                    draw_rows(ui);
                }
            }
            Err(e) => {
                ctx::toast(ui, "error", "Couldn't import", &ctx::err(&e));
            }
        }
    });
}

fn browse(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);
    c.set_browsing(true);
    let app2 = app.clone();
    pick(app, ui, true, "Choose a launcher's folder or an instance folder", move |ui, path| {
        let c = Create::get(ui);
        let Some(path) = path else {
            c.set_browsing(false);
            return;
        };
        app2.spawn(async move { imp::import_inspect(path.to_string_lossy().to_string()).await }, |ui, result| {
            Create::get(ui).set_browsing(false);
            match result {
                Ok(found) if found.is_empty() => {
                ctx::toast(ui, "error", "Nothing to import there", "Pick a launcher's data folder, or one instance's folder.");
            }
                Ok(found) => {
                    let n = found.len();
                    absorb(found);
                    draw_rows(ui);
                    ctx::toast(ui, "success", &format!("Found {}", plural(n, "instance", "instances")), "");
                }
                Err(e) => {
                ctx::toast(ui, "error", "Couldn't read that folder", &ctx::err(&e));
            }
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Import a modpack file

fn choose_pack(app: &Arc<App>, ui: &AppWindow) {
    let app2 = app.clone();
    pick(app, ui, false, "Choose a modpack file", move |ui, path| {
        let Some(path) = path else { return };
        let c = Create::get(ui);
        c.set_pack_state("loading".into());
        c.set_pack_error("".into());
        let p2 = path.clone();
        app2.spawn(async move { tokio::task::spawn_blocking(move || mr::modpack_preview_with(&p2)).await.map_err(|e| e.to_string()).and_then(|r| r.map_err(ctx::err)) }, move |ui, result| {
            let c = Create::get(ui);
            match result {
                Ok(preview) => {
                    st(|s| s.pack_path = Some(path.clone()));
                    c.set_pack_path(path.to_string_lossy().to_string().into());
                    c.set_pack_file(path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().into());
                    let mut info = vec![format!("{} {}", loader_label(preview.loader.as_str()), preview.loader_version.clone().unwrap_or_default()).trim().to_string(), format!("Minecraft {}", preview.game_version), plural(preview.file_count, "file", "files")];
                    if preview.total_size > 0 {
                        info.push(size_label(preview.total_size));
                    }
                    c.set_pack_info(info.join(" · ").into());
                    c.set_pack_summary(preview.summary.clone().unwrap_or_default().into());
                    c.set_pack_name(preview.name.clone().into());
                    c.set_pack_state("ok".into());
                }
                Err(e) => {
                    let had = st(|s| s.pack_path.is_some());
                    c.set_pack_error(format!("That file isn't a modpack Orbit can read. {e}").into());
                    c.set_pack_state("error".into());
                    if !had {
                        c.set_pack_path("".into());
                    }
                }
            }
        });
    });
}

fn import_pack(app: &Arc<App>, ui: &AppWindow) {
    let Some(path) = st(|s| s.pack_path.clone()) else { return };
    let c = Create::get(ui);
    let name = c.get_pack_name().trim().to_string();
    c.set_importing(true);
    c.set_pack_error("".into());
    let app2 = app.clone();
    let app3 = app.clone();
    app.spawn(async move { mr::modpack_import_with(&app2.host, &app2.state, path, (!name.is_empty()).then_some(name)).await }, move |ui, result| {
        let c = Create::get(ui);
        c.set_importing(false);
        match result {
            Ok(instance) => {
                c.set_import_open(false);
                lobby::refresh();
                lobby::select_id(&app3, &instance.id);
                let skipped = instance.skipped_files.len();
                let body = if skipped > 0 { format!("{} couldn't be downloaded and were left out.", plural(skipped, "file", "files")) } else { "It's selected on the Play page.".into() };
                let id = instance.id.clone();
                ctx::toast_with(ui, "success", &format!("Imported {}", instance.name), &body, "Open instance", Some(Rc::new(move |ui: &AppWindow| Nav::get(ui).invoke_open_instance(id.clone().into()))));
            }
            Err(e) => {
                c.set_pack_error(ctx::err(&e).into());
                c.set_pack_state("error".into());
            }
        }
    });
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let c = Create::get(ui);

    macro_rules! on {
        ($setter:ident, |$app:ident, $ui:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let a = app.clone();
            c.$setter(move |$($arg: $ty),*| {
                let $app = &a;
                if let Some(ui) = a.weak.upgrade() {
                    let $ui = &ui;
                    $body
                }
            });
        }};
    }

    on!(on_new_instance, |app, ui| { open_new(app, ui) });
    on!(on_import, |app, ui| { open_import(app, ui) });
    on!(on_close_new, |_app, ui| { Create::get(ui).set_new_open(false) });
    on!(on_version_changed, |app, ui, _i: i32| { load_loader_versions(app, ui) });
    on!(on_snapshots_changed, |app, ui, _on: bool| { load_versions(app, ui) });
    on!(on_loader_changed, |app, ui, _i: i32| { load_loader_versions(app, ui) });
    on!(on_create, |app, ui| { create(app, ui) });
    on!(on_close_import, |_app, ui| { Create::get(ui).set_import_open(false) });
    on!(on_toggle_row, |_app, ui, i: i32| {
        if let Some(index) = candidate_index(ui, i as usize) {
            st(|s| s.checked[index] = !s.checked[index]);
            draw_rows(ui);
        }
    });
    on!(on_toggle_launcher, |_app, ui, i: i32| {
        st(|s| {
            let Some((name, _)) = s.installed.get(i as usize) else { return };
            let theirs: Vec<usize> = (0..s.candidates.len()).filter(|i| &s.candidates[*i].source == name && can_import(&s.candidates[*i])).collect();
            let on = !theirs.iter().all(|i| s.checked[*i]);
            for i in theirs {
                s.checked[i] = on;
            }
        });
        draw_rows(ui);
    });
    on!(on_browse, |app, ui| { browse(app, ui) });
    on!(on_run_import, |app, ui| { run_import(app, ui) });
    on!(on_choose_pack, |app, ui| { choose_pack(app, ui) });
    on!(on_import_pack, |app, ui| { import_pack(app, ui) });
}
