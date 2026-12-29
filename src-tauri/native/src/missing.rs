//! Finishing a modpack: some authors only let CurseForge's own website hand out their files. This sheet
//! opens those pages in the player's browser and puts each finished download in the instance.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use orbit_launcher_lib::commands::{instance as inst, modrinth as mr, system};
use orbit_launcher_lib::core::instance::MissingFile;
use slint::{ComponentHandle, Global, ModelRc, VecModel};

use crate::ctx::{self, App};
use crate::{instance_page, AppWindow, Missing, MissingRow};

/// How often the downloads folder is looked at while the sheet is open.
const LOOK_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct St {
    /// The instance being finished.
    id: String,
    all: Vec<MissingFile>,
    left: Vec<MissingFile>,
    folder: Option<PathBuf>,
    looking: bool,
    timer: slint::Timer,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

/// Where the browser saves downloads, until the player says otherwise.
fn downloads() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("ORBIT_NATIVE_DOWNLOADS") {
        return Some(dir.into());
    }
    system::downloads_dir()
}

/// Open the sheet for an instance, if it still misses files.
pub fn open(app: &Arc<App>, ui: &AppWindow, id: &str) {
    let Ok(instance) = app.block(inst::instance_get_with(&app.state, id.to_string())) else { return };
    if instance.missing_files.is_empty() {
        return;
    }
    let m = Missing::get(ui);
    st(|s| {
        s.id = id.to_string();
        s.all = instance.missing_files.clone();
        s.left = instance.missing_files;
        if s.folder.is_none() {
            s.folder = downloads();
        }
    });
    m.set_name(instance.name.into());
    draw(ui);
    m.set_open(true);
    look(app, ui);
    let app = app.clone();
    st(|s| {
        s.timer.start(slint::TimerMode::Repeated, LOOK_EVERY, move || {
            if let Some(ui) = app.weak.upgrade() {
                look(&app, &ui);
            }
        })
    });
}

/// How many files an instance still misses, for its page.
pub fn show_on_page(ui: &AppWindow, left: usize) {
    Missing::get(ui).set_page_left(left as i32);
}

fn draw(ui: &AppWindow) {
    let m = Missing::get(ui);
    let (rows, left, folder) = st(|s| {
        let rows: Vec<MissingRow> = s
            .all
            .iter()
            .map(|f| MissingRow { title: f.title.clone().into(), file: f.filename.clone().into(), added: !s.left.contains(f) })
            .collect();
        let folder = s.folder.as_ref().map(|f| f.file_name().unwrap_or(f.as_os_str()).to_string_lossy().to_string());
        (rows, s.left.len(), folder)
    });
    m.set_rows(ModelRc::new(VecModel::from(rows)));
    m.set_left(left as i32);
    m.set_folder(folder.unwrap_or_else(|| "no folder yet".into()).into());
}

/// Put what has arrived in the instance.
fn look(app: &Arc<App>, ui: &AppWindow) {
    let Some((id, folder)) = st(|s| {
        (!s.looking && !s.left.is_empty()).then(|| {
            s.looking = true;
            (s.id.clone(), s.folder.clone())
        })
    }) else {
        return;
    };
    let _ = ui;
    let app2 = app.clone();
    let app3 = app.clone();
    let id2 = id.clone();
    app.spawn(async move { mr::missing_files_collect_with(&app2.state, &id2, folder).await }, move |ui, result| {
        st(|s| s.looking = false);
        // The sheet moved on to another instance meanwhile.
        if st(|s| s.id != id) {
            return;
        }
        match result {
            Ok(left) => {
                if st(|s| s.left.len()) == left.len() {
                    return;
                }
                if left.is_empty() {
                    st(|s| s.timer.stop());
                }
                st(|s| s.left = left);
                draw(ui);
                instance_page::content_changed(&app3, ui, &id);
            }
            Err(e) => {
                // Deleted or renamed: there's nothing left to finish here.
                log::warn!("looking for the pack's files stopped: {e}");
                st(|s| s.timer.stop());
                Missing::get(ui).set_open(false);
            }
        }
    });
}

fn open_page(url: &str) {
    if !url.starts_with("https://www.curseforge.com/") {
        log::warn!("not a CurseForge page: {url}");
        return;
    }
    // ORBIT_NATIVE_NO_BROWSER: for screenshot runs, which must not open the real browser.
    if std::env::var_os("ORBIT_NATIVE_NO_BROWSER").is_some() {
        log::info!("would open {url}");
        return;
    }
    if let Err(e) = system::open_url_with(url) {
        log::warn!("couldn't open {url}: {e}");
    }
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    let m = Missing::get(ui);
    m.on_open_all(|| {
        // A moment apart, so the browser opens every one as a tab.
        for (i, file) in st(|s| s.left.clone()).into_iter().enumerate() {
            slint::Timer::single_shot(Duration::from_millis(400 * i as u64), move || open_page(&file.page));
        }
    });
    m.on_open_one(|i| {
        if let Some(file) = st(|s| s.all.get(i.max(0) as usize).cloned()) {
            open_page(&file.page);
        }
    });
    {
        let app = app.clone();
        m.on_pick_folder(move || {
            let Some(ui) = app.weak.upgrade() else { return };
            let dialog = rfd::AsyncFileDialog::new().set_title("Where does your browser save downloads?");
            let Some(dialog) = instance_page::with_parent(&ui, dialog) else { return };
            let app2 = app.clone();
            app.spawn(async move { dialog.pick_folder().await.map(|f| f.path().to_path_buf()) }, move |ui, folder| {
                if let Some(folder) = folder {
                    st(|s| s.folder = Some(folder));
                    draw(ui);
                    look(&app2, ui);
                }
            });
        });
    }
    let weak = ui.as_weak();
    m.on_close(move || {
        let Some(ui) = weak.upgrade() else { return };
        st(|s| s.timer.stop());
        Missing::get(&ui).set_open(false);
        let left = st(|s| s.left.len());
        if left > 0 {
            let title = if left == 1 { "1 file still to get".to_string() } else { format!("{left} files still to get") };
            ctx::toast(&ui, "info", &title, "You can finish them from the instance's page.");
        }
    });
    // Playing a pack fetched most of what it left out: the rest is up to the player.
    {
        let app = app.clone();
        ctx::on_event(move |ui, event, payload| {
            if event != "pack://missing" {
                return;
            }
            let Some(id) = payload.get("instanceId").and_then(|v| v.as_str()).map(str::to_string) else { return };
            let n = payload.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
            let title = if n == 1 { "1 file of this modpack is left to get".to_string() } else { format!("{n} files of this modpack are left to get") };
            let app = app.clone();
            ctx::toast_with(ui, "info", &title, "They have to come from CurseForge's website.", "Get them", Some(Rc::new(move |ui: &AppWindow| open(&app, ui, &id))));
        });
    }
    let app = app.clone();
    m.on_finish_page(move || {
        if let Some(ui) = app.weak.upgrade() {
            if let Some(id) = instance_page::open_id() {
                open(&app, &ui, &id);
            }
        }
    });
}

/// After a pack is installed: the notification, and the sheet when files are left to get.
pub fn after_install(app: &Arc<App>, ui: &AppWindow, title: &str, instance: &orbit_launcher_lib::core::instance::Instance) {
    // Files nobody hands out any more (deleted from CurseForge): the player should know which.
    let gone = instance.skipped_files.len().saturating_sub(instance.missing_files.len());
    let body = match gone {
        0 => "It's selected on the Play page.".to_string(),
        1 => "1 file isn't available any more and was left out.".to_string(),
        n => format!("{n} files aren't available any more and were left out."),
    };
    let id = instance.id.clone();
    ctx::toast_with(ui, "success", title, &body, "Open instance", Some(Rc::new(move |ui: &AppWindow| crate::Nav::get(ui).invoke_open_instance(id.clone().into()))));
    open(app, ui, &instance.id);
}
