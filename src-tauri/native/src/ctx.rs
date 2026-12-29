//! What every area of the native app shares: the backend handle, the runtime, small image helpers,
//! notifications and the progress line. Each area (lobby.rs, settings.rs, ...) gets an `&Arc<App>`
//! and the window in its `init`, and wires its own globals.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::state::{AppState, Host};
use slint::{Global, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};

use crate::{AppWindow, Progress, ToastItem, Toasts};

/// Pixels made on a worker thread, turned into a slint Image on the UI thread.
pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;


pub struct App {
    /// Never dropped. The app sits in thread-locals, which go only after Windows has ended every other thread:
    /// dropping the runtime then waits for its workers and crashed the launcher each time it closed.
    pub rt: &'static tokio::runtime::Runtime,
    pub host: Host,
    pub state: Arc<AppState>,
    pub weak: Weak<AppWindow>,
    /// Player heads by uuid, fetched once.
    pub heads: Mutex<HashMap<String, Pixels>>,
}

impl App {
    /// Run a future on the backend runtime, then `done` on the UI thread with its result.
    /// Call from the UI thread; `done` may hold UI-only things (models, Rc) since it never leaves it.
    pub fn spawn<T, F>(self: &Arc<Self>, fut: F, done: impl FnOnce(&AppWindow, T) + 'static)
    where
        T: Send + 'static,
        F: std::future::Future<Output = T> + Send + 'static,
    {
        let id = NEXT_JOB.with(|n| {
            let id = n.get();
            n.set(id + 1);
            id
        });
        let boxed: Box<dyn FnOnce(&AppWindow, Box<dyn std::any::Any>)> = Box::new(move |ui, value| {
            if let Ok(value) = value.downcast::<T>() {
                done(ui, *value);
            }
        });
        JOBS.with(|j| j.borrow_mut().insert(id, boxed));
        let weak = self.weak.clone();
        self.rt.spawn(async move {
            let value = fut.await;
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Some(done) = JOBS.with(|j| j.borrow_mut().remove(&id)) {
                    done(&ui, Box::new(value));
                }
            });
        });
    }

    /// Blocks the UI thread: only for quick local reads (files on disk, in-memory state).
    pub fn block<T>(&self, fut: impl std::future::Future<Output = T>) -> T {
        self.rt.block_on(fut)
    }

    /// A player's head (64px), from cache or mc-heads; `done` runs on the UI thread.
    pub fn head(self: &Arc<Self>, uuid: &str, done: impl FnOnce(&AppWindow, Image) + 'static) {
        if let Some(px) = self.heads.lock().unwrap().get(uuid).cloned() {
            if let Some(ui) = self.weak.upgrade() {
                done(&ui, Image::from_rgba8(px));
            }
            return;
        }
        let app = self.clone();
        let uuid = uuid.to_string();
        self.spawn(
            async move {
                let face = fetch_image(&app.state.http, &format!("https://mc-heads.net/avatar/{uuid}/64")).await?;
                let px = pixels(&face);
                app.heads.lock().unwrap().insert(uuid, px.clone());
                Some(px)
            },
            move |ui, px| {
                if let Some(px) = px {
                    done(ui, Image::from_rgba8(px));
                }
            },
        );
    }
}

thread_local! {
    static NEXT_JOB: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
    static JOBS: std::cell::RefCell<HashMap<u64, Box<dyn FnOnce(&AppWindow, Box<dyn std::any::Any>)>>> = std::cell::RefCell::new(HashMap::new());
}

pub fn decode(bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory(bytes).map(|i| i.to_rgba8()).unwrap_or_else(|_| image::RgbaImage::new(1, 1))
}

pub fn pixels(img: &image::RgbaImage) -> Pixels {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

pub fn image_of(img: &image::RgbaImage) -> Image {
    Image::from_rgba8(pixels(img))
}

pub async fn fetch_image(http: &reqwest::Client, url: &str) -> Option<image::RgbaImage> {
    let bytes = http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    image::load_from_memory(&bytes).ok().map(|i| i.to_rgba8())
}

/// Fetches an image and shrinks it to at most `max` px on its long side (icons, thumbnails).
pub async fn fetch_thumb(http: &reqwest::Client, url: &str, max: u32) -> Option<Pixels> {
    let img = fetch_image(http, url).await?;
    let img = if img.width() > max || img.height() > max {
        image::imageops::thumbnail(&img, max.min(img.width()), (max * img.height() / img.width().max(1)).clamp(1, max))
    } else {
        img
    };
    Some(pixels(&img))
}

/// A player's face (with the hat layer) cut from their skin texture.
pub fn face_from_skin(skin: &image::RgbaImage) -> image::RgbaImage {
    let mut face = image::imageops::crop_imm(skin, 8, 8, 8, 8).to_image();
    if skin.width() >= 48 {
        let hat = image::imageops::crop_imm(skin, 40, 8, 8, 8).to_image();
        image::imageops::overlay(&mut face, &hat, 0, 0);
    }
    image::imageops::resize(&face, 64, 64, image::imageops::FilterType::Nearest)
}

pub fn loader_label(loader: &str) -> String {
    match loader {
        "fabric" => "Fabric".into(),
        "forge" => "Forge".into(),
        "neoforge" => "NeoForge".into(),
        "quilt" => "Quilt".into(),
        "vanilla" | "" => "Vanilla".into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// "3 min ago", "yesterday", ... from an RFC 3339 time.
pub fn ago(rfc3339: &str) -> String {
    let Ok(when) = chrono::DateTime::parse_from_rfc3339(rfc3339) else { return String::new() };
    let secs = (chrono::Utc::now() - when.with_timezone(&chrono::Utc)).num_seconds().max(0);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        86400..=172799 => "yesterday".into(),
        172800..=5183999 => format!("{} days ago", secs / 86400),
        5184000..=31535999 => format!("{} months ago", secs / 2592000),
        31536000..=63071999 => "1 year ago".into(),
        _ => format!("{} years ago", secs / 31536000),
    }
}

/// "1.2 MB", "340 KB".
pub fn size_label(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1048575 => format!("{:.0} KB", bytes as f64 / 1024.0),
        1048576..=1073741823 => format!("{:.1} MB", bytes as f64 / 1048576.0),
        _ => format!("{:.2} GB", bytes as f64 / 1073741824.0),
    }
}

/// "1.2M", "34k", "980".
pub fn count_label(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=999_999 => format!("{:.0}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Backend errors read as sentences.
pub fn err(e: impl std::fmt::Display) -> String {
    let text = e.to_string();
    let mut c = text.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => "Something went wrong.".into(),
    }
}

// ---------- notifications ----------

thread_local! {
    static NEXT_TOAST: std::cell::Cell<i32> = const { std::cell::Cell::new(1) };
    static TOAST_ACTIONS: std::cell::RefCell<HashMap<i32, Rc<dyn Fn(&AppWindow)>>> = std::cell::RefCell::new(HashMap::new());
}

fn toast_model() -> Rc<VecModel<ToastItem>> {
    TOASTS.with(|t| t.clone())
}

thread_local! {
    static TOASTS: Rc<VecModel<ToastItem>> = Rc::new(VecModel::default());
}

/// Show a notification. kind: info | success | error | call | message.
/// Info and success leave by themselves after a few seconds; errors after a little longer.
pub fn toast(ui: &AppWindow, kind: &str, title: &str, body: &str) -> i32 {
    toast_with(ui, kind, title, body, "", None)
}

/// A notification with one action button (e.g. "Answer", "Open", "Restart").
pub fn toast_with(ui: &AppWindow, kind: &str, title: &str, body: &str, action: &str, on_action: Option<Rc<dyn Fn(&AppWindow)>>) -> i32 {
    let id = NEXT_TOAST.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    let model = toast_model();
    // At most four at once: the oldest goes.
    while model.row_count() >= 4 {
        dismiss(ui, model.row_data(0).map(|t| t.id).unwrap_or(0));
    }
    model.push(ToastItem { id, kind: kind.into(), title: title.into(), body: body.into(), action: action.into() });
    if let Some(f) = on_action {
        TOAST_ACTIONS.with(|a| a.borrow_mut().insert(id, f));
    }
    let lasts = match kind {
        "call" => None,
        "error" => Some(9),
        "message" => Some(7),
        _ => Some(5),
    };
    if let Some(secs) = lasts {
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_secs(secs), move || {
            if let Some(ui) = weak.upgrade() {
                dismiss(&ui, id);
            }
        });
    }
    id
}

pub fn dismiss(_ui: &AppWindow, id: i32) {
    TOASTS.with(|model| {
        if let Some(i) = (0..model.row_count()).find(|&i| model.row_data(i).map(|t| t.id) == Some(id)) {
            model.remove(i);
        }
    });
    TOAST_ACTIONS.with(|a| a.borrow_mut().remove(&id));
}

pub fn init_toasts(ui: &AppWindow) {
    TOASTS.with(|model| Toasts::get(ui).set_items(ModelRc::from(model.clone())));
    let weak = ui.as_weak();
    Toasts::get(ui).on_dismiss(move |id| {
        if let Some(ui) = weak.upgrade() {
            dismiss(&ui, id);
        }
    });
    let weak = ui.as_weak();
    Toasts::get(ui).on_act(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let action = TOAST_ACTIONS.with(|a| a.borrow().get(&id).cloned());
        dismiss(&ui, id);
        if let Some(f) = action {
            f(&ui);
        }
    });
}

// ---------- the progress line ----------

/// Downloads and installs report here (from `download://progress` events).
pub fn progress(ui: &AppWindow, label: &str, fraction: f32) {
    let p = Progress::get(ui);
    p.set_active(!label.is_empty());
    p.set_label(label.into());
    p.set_fraction(fraction);
}

// ---------- page changes and backend events, for any area to hook ----------

thread_local! {
    static PAGE_HOOKS: std::cell::RefCell<Vec<Rc<dyn Fn(&AppWindow, &str)>>> = const { std::cell::RefCell::new(Vec::new()) };
    static EVENT_HOOKS: std::cell::RefCell<Vec<Rc<dyn Fn(&AppWindow, &str, &serde_json::Value)>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `f(ui, page)` runs each time the user goes to a page (Nav.go). Load the page's data here.
pub fn on_page(f: impl Fn(&AppWindow, &str) + 'static) {
    PAGE_HOOKS.with(|h| h.borrow_mut().push(Rc::new(f)));
}

/// `f(ui, event, payload)` runs on the UI thread for every backend event
/// (download://progress, game://exit, game://log, party://..., social://...).
pub fn on_event(f: impl Fn(&AppWindow, &str, &serde_json::Value) + 'static) {
    EVENT_HOOKS.with(|h| h.borrow_mut().push(Rc::new(f)));
}

pub(crate) fn fire_page(ui: &AppWindow, page: &str) {
    let hooks = PAGE_HOOKS.with(|h| h.borrow().clone());
    for f in hooks {
        f(ui, page);
    }
}

pub(crate) fn fire_event(ui: &AppWindow, event: &str, payload: &serde_json::Value) {
    let hooks = EVENT_HOOKS.with(|h| h.borrow().clone());
    for f in hooks {
        f(ui, event, payload);
    }
}
