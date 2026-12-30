//! The file editor: Monaco, the editor from Visual Studio Code, in a web view laid over its place on the Servers page.
//! It exists only while a file is open, so the launcher stays as light as before without one. The page and Monaco come
//! from inside the launcher (assets/editor), and nothing else can be loaded in it.
//!
//! A web view is always on top of what Slint draws, so it's hidden whenever anything covers its place.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::http::{header, Response, StatusCode};
use wry::{NewWindowResponse, Rect, WebContext, WebView, WebViewBuilder};

use crate::{AppWindow, Hosting};
use slint::Global;

const SCHEME: &str = "orbit-editor";
const BACKGROUND: (u8, u8, u8, u8) = (0x0e, 0x0f, 0x13, 0xff);
/// Its place tells where it is on every frame while it's on screen; silent this long means it's gone.
const GONE: Duration = Duration::from_millis(150);

pub enum Said {
    /// The page is up.
    Ready,
    /// This file is on screen.
    Open(u64),
    Dirty(u64, bool),
    Save { file: u64, version: u64, text: String },
}

pub struct Doc<'a> {
    pub id: u64,
    pub name: &'a str,
    pub text: &'a str,
    pub read_only: bool,
    /// Start at the last line (logs).
    pub at_end: bool,
}

struct Ed {
    view: WebView,
    /// Its files (cache) go with it.
    _context: WebContext,
    ready: bool,
    waiting: Option<String>,
    at: (i32, i32, u32, u32),
    zoom: f64,
    shown: bool,
    /// It gets the keyboard as soon as it's on screen.
    wants_keys: bool,
}

#[derive(Default)]
struct Place {
    /// x, y, width, height in the window, as Slint counts
    rect: (f32, f32, f32, f32),
    told: Option<Instant>,
}

thread_local! {
    static ED: RefCell<Option<Ed>> = const { RefCell::new(None) };
    static PLACE: RefCell<Place> = RefCell::new(Place::default());
    static TIMER: slint::Timer = slint::Timer::default();
}

/// A file of the page, from inside the launcher.
fn asset(path: &str) -> Option<(&'static str, Cow<'static, [u8]>)> {
    static MONACO: OnceLock<Mutex<zip::ZipArchive<Cursor<&'static [u8]>>>> = OnceLock::new();
    let kind = match path.rsplit('.').next()? {
        "html" => "text/html",
        "js" => "text/javascript",
        "css" => "text/css",
        "ttf" => "font/ttf",
        _ => return None,
    };
    let body = match path {
        "editor.html" => Cow::Borrowed(&include_bytes!("../assets/editor/editor.html")[..]),
        "editor.js" => Cow::Borrowed(&include_bytes!("../assets/editor/editor.js")[..]),
        _ => {
            let zip = MONACO.get_or_init(|| Mutex::new(zip::ZipArchive::new(Cursor::new(&include_bytes!("../assets/editor/monaco.zip")[..])).expect("Monaco is inside the launcher")));
            let mut zip = zip.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            zip.by_name(path).ok()?.read_to_end(&mut out).ok()?;
            Cow::Owned(out)
        }
    };
    Some((kind, body))
}

fn heard(text: &str) -> Option<Said> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let file = v["file"].as_u64();
    match v["is"].as_str()? {
        "ready" => Some(Said::Ready),
        "open" => Some(Said::Open(file?)),
        "dirty" => Some(Said::Dirty(file?, v["dirty"].as_bool()?)),
        "save" => Some(Said::Save { file: file?, version: v["version"].as_u64()?, text: v["text"].as_str()?.to_string() }),
        _ => None,
    }
}

/// Is this address the page itself?
fn is_ours(url: &str) -> bool {
    url == "about:blank" || ["http", "https"].iter().any(|s| url.starts_with(&format!("{s}://{SCHEME}.localhost/"))) || url.starts_with(&format!("{SCHEME}://localhost/"))
}

/// Starts the editor if it isn't there yet. Not from inside a borrow: Windows runs other events while it starts.
fn start(ui: &AppWindow, data: &Path, on_said: fn(&AppWindow, Said)) -> Result<(), String> {
    if ED.with(|e| e.borrow().is_some()) {
        return Ok(());
    }
    // where WebView2 keeps its cache; beside the exe otherwise, which may be read-only
    let mut context = WebContext::new(Some(data.join("cache").join("editor")));
    let weak = ui.as_weak();
    let builder = WebViewBuilder::new_with_web_context(&mut context)
        .with_custom_protocol(SCHEME.into(), |_, request| {
            let (status, kind, body) = match asset(request.uri().path().trim_start_matches('/')) {
                Some((kind, body)) => (StatusCode::OK, kind, body),
                None => (StatusCode::NOT_FOUND, "text/plain", Cow::Borrowed(&b""[..])),
            };
            Response::builder().status(status).header(header::CONTENT_TYPE, kind).header("X-Content-Type-Options", "nosniff").body(body).unwrap_or_default()
        })
        .with_ipc_handler(move |request| {
            if let Some(said) = heard(request.body()) {
                // not from in here: the answer may close the view that's talking
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if matches!(said, Said::Ready) {
                        ready();
                    }
                    on_said(&ui, said);
                });
            }
        })
        .with_navigation_handler(|url| is_ours(&url))
        .with_new_window_req_handler(|url, _| {
            // Ctrl+click on a link in a file
            let _ = orbit_launcher_lib::commands::system::open_url_with(&url);
            NewWindowResponse::Deny
        })
        .with_background_color(BACKGROUND)
        .with_devtools(false)
        .with_visible(false)
        .with_focused(false)
        .with_bounds(Rect { position: PhysicalPosition::new(0, 0).into(), size: PhysicalSize::new(400u32, 300u32).into() })
        .with_url(format!("{SCHEME}://localhost/editor.html"));
    #[cfg(windows)]
    let builder = {
        use wry::WebViewBuilderExtWindows;
        // no F5, no Ctrl+P: the editor has its own keys
        builder.with_browser_accelerator_keys(false).with_default_context_menus(false).with_theme(wry::Theme::Dark)
    };
    let view = ui.window().with_winit_window(|w| builder.build_as_child(w)).ok_or("There's no window yet.")?.map_err(|e| e.to_string())?;
    ED.with(|e| *e.borrow_mut() = Some(Ed { view, _context: context, ready: false, waiting: None, at: (0, 0, 0, 0), zoom: 1.0, shown: false, wants_keys: false }));
    let weak = ui.as_weak();
    TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            if let Some(ui) = weak.upgrade() {
                follow(&ui);
            }
        })
    });
    Ok(())
}

fn run(js: &str) {
    ED.with(|e| {
        if let Some(ed) = e.borrow().as_ref() {
            if let Err(error) = ed.view.evaluate_script(js) {
                log::warn!("editor: {error}");
            }
        }
    });
}

fn ready() {
    let waiting = ED.with(|e| {
        let mut e = e.borrow_mut();
        let ed = e.as_mut()?;
        ed.ready = true;
        ed.waiting.take()
    });
    if let Some(js) = waiting {
        run(&js);
    }
}

/// Shows a file. Says why when this PC can't show the editor.
pub fn open(ui: &AppWindow, data: &Path, doc: Doc, on_said: fn(&AppWindow, Said)) -> Result<(), String> {
    start(ui, data, on_said)?;
    let js = format!("orbit.open({})", serde_json::json!({ "id": doc.id, "name": doc.name, "text": doc.text, "readOnly": doc.read_only, "atEnd": doc.at_end }));
    let now = ED.with(|e| {
        let mut e = e.borrow_mut();
        let ed = e.as_mut()?;
        ed.wants_keys = true;
        if ed.ready {
            return Some(js);
        }
        ed.waiting = Some(js);
        None
    });
    if let Some(js) = now {
        run(&js);
    }
    Ok(())
}

/// Asks for the text; it comes as [`Said::Save`].
pub fn save() {
    run("orbit.save()");
}

/// Type on in the text, after a button beside it was used.
pub fn focus() {
    ED.with(|e| {
        if let Some(ed) = e.borrow_mut().as_mut() {
            ed.wants_keys = true;
        }
    });
}

pub fn saved(file: u64, version: u64) {
    run(&format!("orbit.saved({file}, {version})"));
}

/// The file on screen has a new text on disk. Does nothing if it's being edited.
pub fn refresh(file: u64, text: &str) {
    run(&format!("orbit.refresh({file}, {})", serde_json::json!(text)));
}

/// Ends the editor and everything it runs. Not from inside [`Said`] handling of the page itself (`start` sees to that).
pub fn close() {
    TIMER.with(|t| t.stop());
    let ed = ED.with(|e| e.borrow_mut().take());
    if let Some(ed) = &ed {
        let _ = ed.view.focus_parent();
    }
}

/// Where its place is, told by the page on every frame while it's on screen.
pub fn place(x: f32, y: f32, w: f32, h: f32) {
    PLACE.with(|p| *p.borrow_mut() = Place { rect: (x, y, w, h), told: Some(Instant::now()) });
}

/// Keeps the view over its place, and out of the way of anything drawn there.
fn follow(ui: &AppWindow) {
    let Some((dpi, active)) = ui.window().with_winit_window(|w| (w.scale_factor(), w.has_focus())) else { return };
    let scale = ui.window().scale_factor();
    let (at, there) = PLACE.with(|p| {
        let p = p.borrow();
        let (x, y, w, h) = p.rect;
        let px = |v: f32| (v * scale).round();
        ((px(x) as i32, px(y) as i32, px(w).max(0.0) as u32, px(h).max(0.0) as u32), p.told.is_some_and(|t| t.elapsed() < GONE))
    });
    ED.with(|e| {
        let mut e = e.borrow_mut();
        let Some(ed) = e.as_mut() else { return };
        // still while the page glides in, so it doesn't trail behind it
        let settled = ed.at == at;
        let show = ed.ready && there && !Hosting::get(ui).get_covered() && at.2 > 40 && at.3 > 40 && (settled || ed.shown);
        if !settled {
            ed.at = at;
            let _ = ed.view.set_bounds(Rect { position: PhysicalPosition::new(at.0, at.1).into(), size: PhysicalSize::new(at.2, at.3).into() });
        }
        // the launcher zooms its whole interface on big windows; the text goes with it
        let zoom = (scale as f64 / dpi.max(0.1) * 100.0).round() / 100.0;
        if ed.zoom != zoom {
            ed.zoom = zoom;
            let _ = ed.view.zoom(zoom);
        }
        if ed.shown != show {
            ed.shown = show;
            let _ = ed.view.set_visible(show);
            if !show {
                let _ = ed.view.focus_parent();
            }
        }
        // never while another program is in front
        if ed.shown && ed.wants_keys && active {
            ed.wants_keys = false;
            let _ = ed.view.focus();
        }
    });
}

/// A click beside the editor takes the keyboard back: Windows leaves it with the web view otherwise.
pub fn clicked_beside() {
    ED.with(|e| {
        if let Some(ed) = e.borrow().as_ref() {
            let _ = ed.view.focus_parent();
        }
    });
}

/// Debug builds: runs a script in the page, for tests.
#[cfg(debug_assertions)]
pub fn test_script(js: &str) {
    run(js);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_the_page_asks_for_is_inside() {
        for (file, kind) in [("editor.html", "text/html"), ("editor.js", "text/javascript"), ("vs/loader.js", "text/javascript"), ("vs/editor/editor.main.js", "text/javascript"), ("vs/editor/editor.main.css", "text/css")] {
            let (k, body) = asset(file).unwrap_or_else(|| panic!("{file}"));
            assert!(k == kind && !body.is_empty(), "{file}");
        }
        for bad in ["", "nope.js", "../Cargo.toml", "LICENSE.txt", "vs"] {
            assert!(asset(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn goes_nowhere_else() {
        for ours in ["http://orbit-editor.localhost/editor.html", "orbit-editor://localhost/editor.html"] {
            assert!(is_ours(ours), "{ours}");
        }
        for other in ["https://example.com/", "http://orbit-editor.localhost.evil.example/", "file:///C:/x", "javascript:alert(1)", "http://localhost/"] {
            assert!(!is_ours(other), "{other}");
        }
        assert!(matches!(heard(r#"{"is":"save","file":3,"version":9,"text":"a"}"#), Some(Said::Save { file: 3, version: 9, text }) if text == "a"));
        for bad in ["", "{}", r#"{"is":"save","file":3}"#, r#"{"is":"format"}"#, "[1]"] {
            assert!(heard(bad).is_none(), "{bad}");
        }
    }
}
