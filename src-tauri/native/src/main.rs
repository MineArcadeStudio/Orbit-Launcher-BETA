//! Orbit Launcher's native front end (Slint), driven by the same Rust backend as the Tauri app.
//! No web view, except the file editor while a file is open (editor.rs). Each area lives in its own module and wires its own globals in `init`:
//! lobby (Play page), friends, account, settings, discover, instance_page, create, news.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod corners;
mod create;
mod ctx;
mod discover;
#[cfg(windows)]
mod drag;
#[cfg(any(windows, target_os = "macos"))]
mod editor;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "editor_none.rs"]
mod editor;
mod friends;
mod gpu;
mod instance_page;
mod intro;
mod launchers;
mod lobby;
mod missing;
mod news;
mod pictures;
mod server_files;
mod servers;
mod settings;
mod wardrobe;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::state::Host;
use slint::{Global, ComponentHandle, Image};

slint::include_modules!();

/// The meadow of src/assets/alpine-meadow.jpg at dusk: in daylight it was too bright for white text.
static MEADOW: &[u8] = include_bytes!("../../../src/assets/evening-meadow.jpg");
static SNOW_DUSK: &[u8] = include_bytes!("../../../src/assets/festive/snow-dusk.jpg");

const GLASS_KNEE: f32 = 74.0;

fn luma(p: [u8; 4]) -> f32 {
    0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32
}

/// The world and a softly blurred copy of it, which glass shows through.
fn backgrounds(december: bool) -> (ctx::Pixels, ctx::Pixels) {
    let sharp = ctx::decode(if december { SNOW_DUSK } else { MEADOW });
    let small = image::imageops::resize(&sharp, 480, (480 * sharp.height() / sharp.width().max(1)).max(1), image::imageops::FilterType::Triangle);
    let mut blurred = image::imageops::fast_blur(&small, 7.0);
    // Glass lifts what's behind it a little, but white and gray text sits on it: bright spots are held
    // near GLASS_KNEE, keeping their color.
    for p in blurred.pixels_mut() {
        let light = luma(p.0) * 1.06;
        let held = if light > GLASS_KNEE { GLASS_KNEE + (light - GLASS_KNEE) * 0.12 } else { light };
        let scale = 1.06 * held / light.max(1.0);
        for c in 0..3 {
            p[c] = (p[c] as f32 * scale).min(255.0) as u8;
        }
    }
    (ctx::pixels(&sharp), ctx::pixels(&blurred))
}

/// Writes the native app's log next to the regular launcher's logs.
fn start_logging(root: &std::path::Path) {
    struct FileLog(Mutex<std::fs::File>);
    impl log::Log for FileLog {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Info || m.target().starts_with("orbit")
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                use std::io::Write;
                let line = format!("{} [{}] {}: {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), r.level(), r.target(), r.args());
                let _ = self.0.lock().unwrap().write_all(line.as_bytes());
            }
        }
        fn flush(&self) {}
    }
    let dir = root.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("native.log");
    // Keep the last one too, and start fresh once it gets big.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000) {
        let _ = std::fs::rename(&path, dir.join("native-old.log"));
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if log::set_boxed_logger(Box::new(FileLog(Mutex::new(file)))).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    }
    // A crash leaves its reason in the log (Get logs picks it up); the app has no console to print to.
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        log::error!("crashed on thread {}: {info}\n{}", thread.name().unwrap_or("?"), std::backtrace::Backtrace::force_capture());
    }));
}

fn main() {
    #[cfg(debug_assertions)]
    wardrobe::debug_shots();
    let paths = orbit_launcher_lib::paths();
    start_logging(&paths.root);
    log::info!("Orbit Launcher (native) {} starting", env!("CARGO_PKG_VERSION"));
    // the graphics the player chose (before the window, so the drivers see it)
    gpu::apply_saved(&paths.root);

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(error) => {
            log::error!("the window couldn't be opened: {error}");
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("Orbit Launcher")
                .set_description(format!("Orbit Launcher couldn't open its window.\n\n{error}\n\nUpdating your graphics driver usually fixes this."))
                .show();
            std::process::exit(1);
        }
    };
    gpu::log_renderer(&ui);
    ui.window().set_size(slint::LogicalSize::new(1280.0, 800.0));
    // Debug builds: ORBIT_NATIVE_WINDOW_POS=x,y opens the window there (testing on another screen).
    #[cfg(debug_assertions)]
    if let Some((x, y)) = std::env::var("ORBIT_NATIVE_WINDOW_POS").ok().and_then(|v| v.split_once(',').and_then(|(x, y)| Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?)))) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    let weak = ui.as_weak();

    // Backend events come back on the UI thread and go to every area that listens.
    let emit_weak = weak.clone();
    let emit: Arc<dyn Fn(&str, serde_json::Value) + Send + Sync> = Arc::new(move |event, payload| {
        // Friends' voices go straight to the speakers, not through the window's thread.
        if event == "party-voice" {
            return friends::party::hear(&payload);
        }
        let event = event.to_string();
        let _ = emit_weak.upgrade_in_event_loop(move |ui| ctx::fire_event(&ui, &event, &payload));
    });

    let rt: &'static tokio::runtime::Runtime = Box::leak(Box::new(tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime")));
    let host = {
        let _guard = rt.enter();
        match orbit_launcher_lib::native_host(paths, emit) {
            Ok(host) => host,
            Err(error) => {
                log::error!("failed to start: {error}");
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("Orbit Launcher")
                    .set_description(format!("Orbit Launcher couldn't start.\n\n{error}"))
                    .show();
                std::process::exit(1);
            }
        }
    };
    let state = match &host {
        Host::Native { state, .. } => state.clone(),
        _ => unreachable!(),
    };
    let app = Arc::new(ctx::App { rt, host, state, weak: weak.clone(), heads: Mutex::new(HashMap::new()) });

    // The world, sharp and blurred; December brings snow.
    let december = chrono::Local::now().format("%m").to_string() == "12";
    let (sharp, blurred) = backgrounds(december);
    World::get(&ui).set_sharp(Image::from_rgba8(sharp));
    World::get(&ui).set_blurred(Image::from_rgba8(blurred));
    let shell = Shell::get(&ui);
    shell.set_festive(december);

    ctx::init_toasts(&ui);
    // Downloads and installs: the one progress line in the top bar.
    ctx::on_event(|ui, event, payload| {
        if event != "download://progress" {
            return;
        }
        let label = payload.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let finished = payload.get("finished").and_then(|v| v.as_bool()).unwrap_or(false);
        let total = payload.get("files_total").or(payload.get("filesTotal")).and_then(|v| v.as_u64()).unwrap_or(0);
        let done = payload.get("files_done").or(payload.get("filesDone")).and_then(|v| v.as_u64()).unwrap_or(0);
        if finished {
            ctx::progress(ui, "", -1.0);
        } else if total > 0 {
            ctx::progress(ui, &format!("{label} · {done} of {total}"), done as f32 / total as f32);
        } else {
            ctx::progress(ui, &label, -1.0);
        }
    });
    ctx::on_event(|_, event, _| {
        if event == "game://exit" {
            lobby::refresh();
        }
    });

    // Pages load what they need when you go to them.
    Nav::get(&ui).on_go(|page| {
        if let Some(ui) = slint::Weak::<AppWindow>::upgrade(&ctx_weak()) {
            ctx::fire_page(&ui, &page);
        }
    });
    WEAK.with(|w| *w.borrow_mut() = Some(weak.clone()));

    // Each area.
    Shell::get(&ui).set_boot_stage("Loading your instances…".into());
    lobby::init(&app, &ui);
    account::init(&app, &ui);
    friends::init(&app, &ui);
    server_files::init(&app, &ui);
    servers::init(&app, &ui);
    settings::init(&app, &ui);
    intro::init(&ui);
    discover::init(&app, &ui);
    instance_page::init(&app, &ui);
    create::init(&app, &ui);
    missing::init(&app, &ui);
    news::init(&app, &ui);
    wardrobe::init(&app, &ui);

    // ---------- the window itself ----------
    {
        let weak = weak.clone();
        shell.on_drag(move || {
            // Automated screenshot runs set this so a synthetic click can never start a real,
            // cursor-following window drag.
            if std::env::var_os("ORBIT_NATIVE_NO_DRAG").is_some() {
                log::info!("window drag requested (ignored in test mode)");
                return;
            }
            if let Some(ui) = weak.upgrade() {
                #[cfg(windows)]
                drag::start(ui.window(), "");
                #[cfg(not(windows))]
                {
                    use slint::winit_030::WinitWindowAccessor;
                    ui.window().with_winit_window(|w| _ = w.drag_window());
                }
            }
        });
    }
    {
        let weak = weak.clone();
        shell.on_minimize(move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let weak = weak.clone();
        shell.on_maximize(move || {
            if let Some(ui) = weak.upgrade() {
                let max = ui.window().is_maximized();
                ui.window().set_maximized(!max);
                ui.set_maximized_now(!max);
            }
        });
    }
    // Resizing from the custom edges, and the friends sidebar's saved width.
    {
        let weak = weak.clone();
        shell.on_resize(move |dir| {
            if std::env::var_os("ORBIT_NATIVE_NO_DRAG").is_some() {
                log::info!("window edge resize requested: {dir} (ignored in test mode)");
                return;
            }
            let Some(ui) = weak.upgrade() else { return };
            #[cfg(windows)]
            drag::start(ui.window(), &dir);
            #[cfg(not(windows))]
            {
                use slint::winit_030::winit::window::ResizeDirection as D;
                use slint::winit_030::WinitWindowAccessor;
                let d = match dir.as_str() {
                    "n" => D::North,
                    "s" => D::South,
                    "e" => D::East,
                    "w" => D::West,
                    "ne" => D::NorthEast,
                    "nw" => D::NorthWest,
                    "se" => D::SouthEast,
                    _ => D::SouthWest,
                };
                ui.window().with_winit_window(|w| _ = w.drag_resize_window(d));
            }
        });
    }
    {
        let path = app.state.paths.root.join("native-ui.json");
        let prefs: serde_json::Value = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        if let Some(w) = prefs.get("friends_w").and_then(|v| v.as_f64()) {
            shell.set_friends_w(w as f32);
        }
        if let Some(h) = prefs.get("friends_hidden").and_then(|v| v.as_bool()) {
            shell.set_friends_hidden(h);
        }
        let weak = weak.clone();
        shell.on_layout_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let sh = Shell::get(&ui);
            let mut prefs: serde_json::Value = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(|v: &serde_json::Value| v.is_object()).unwrap_or_else(|| serde_json::json!({}));
            prefs["friends_w"] = serde_json::json!(sh.get_friends_w());
            prefs["friends_hidden"] = serde_json::json!(sh.get_friends_hidden());
            let _ = std::fs::write(&path, prefs.to_string());
        });
    }
    // Test-only frame recorder: ORBIT_NATIVE_RECORD="<dir>|<start ms>|<length ms>|<every ms>" renders
    // the real frames (not a screen grab) during that window and writes them as PNGs afterwards, so
    // animations can be checked frame by frame. Off unless the variable is set.
    if let Some(spec) = std::env::var_os("ORBIT_NATIVE_RECORD").and_then(|v| v.into_string().ok()) {
        let parts: Vec<&str> = spec.split('|').collect();
        if parts.len() == 4 {
            let dir = std::path::PathBuf::from(parts[0]);
            let start: u64 = parts[1].parse().unwrap_or(10000);
            let len: u64 = parts[2].parse().unwrap_or(3000);
            let every: u64 = parts[3].parse().unwrap_or(33);
            let _ = std::fs::create_dir_all(&dir);
            let weak = weak.clone();
            let t0 = std::time::Instant::now();
            let frames: std::rc::Rc<std::cell::RefCell<Vec<(u64, slint::SharedPixelBuffer<slint::Rgba8Pixel>)>>> = Default::default();
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(every), move || {
                let ms = t0.elapsed().as_millis() as u64;
                if ms < start {
                    return;
                }
                if ms <= start + len {
                    if let Some(ui) = weak.upgrade() {
                        match ui.window().take_snapshot() {
                            Ok(buf) => frames.borrow_mut().push((ms - start, buf)),
                            Err(e) => log::warn!("recorder: snapshot failed at {ms} ms: {e}"),
                        }
                    }
                } else if !frames.borrow().is_empty() {
                    for (i, (at, buf)) in frames.borrow_mut().drain(..).enumerate() {
                        if let Some(img) = image::RgbaImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec()) {
                            let _ = img.save(dir.join(format!("f{:03}-{:05}ms.png", i, at)));
                        }
                    }
                    log::info!("recorder: frames written to {}", dir.display());
                }
            });
            std::mem::forget(timer);
        }
    }
    // Test-only tour: ORBIT_NATIVE_TOUR="<ms>:page:<name>|<ms>:px:<x>,<y>|..." drives the UI on a
    // schedule (pages, the pointer parallax) so recordings don't depend on synthetic clicks.
    if let Some(spec) = std::env::var_os("ORBIT_NATIVE_TOUR").and_then(|v| v.into_string().ok()) {
        for step in spec.split('|') {
            let mut it = step.splitn(3, ':');
            let (Some(ms), Some(kind), Some(arg)) = (it.next(), it.next(), it.next()) else { continue };
            let Ok(ms) = ms.parse::<u64>() else { continue };
            let (kind, arg, weak) = (kind.to_string(), arg.to_string(), weak.clone());
            slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || {
                let Some(ui) = weak.upgrade() else { return };
                match kind.as_str() {
                    "page" => { let _ = ui.global::<Nav>().invoke_show(arg.clone().into()); }
                    "inst" => { let _ = ui.global::<Nav>().invoke_open_instance(arg.clone().into()); }
                    // fills the Friends page with a fake chat (test data only, nothing is sent anywhere)
                    "chatdemo" => {
                        let g = Social::get(&ui);
                        g.set_loaded(true);
                        g.set_signed_in(true);
                        g.set_sel_kind("friend".into());
                        g.set_sel_id("demo".into());
                        g.set_chat_name("TestFriend".into());
                        g.set_chat_status("Online".into());
                        g.set_chat_hello("Say hi".into());
                        let n: usize = arg.parse().unwrap_or(40);
                        let rows: Vec<ChatMsg> = (0..n)
                            .map(|i| ChatMsg {
                                // runs of four from each side, like real chats; the time sits on the last of a run
                                mine: (i / 4) % 2 == 1,
                                text: if i % 7 == 6 { format!("Test message {i} with a longer line of text so the bubble has to wrap onto a second row") } else { ["n", "i", "g", "hey"][i % 4].to_string() }.into(),
                                time: if i % 4 == 3 { "6 Dec, 18:56".into() } else { Default::default() },
                                kind: "text".into(),
                                gap: i % 4 == 0,
                                ..Default::default()
                            })
                            .collect();
                        g.set_messages(slint::ModelRc::new(slint::VecModel::from(rows)));
                        g.set_scroll_tick(g.get_scroll_tick() + 1);
                        // the real friends loader signs the demo out (no account); keep it open
                        let keep = slint::Timer::default();
                        let w2 = weak.clone();
                        keep.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(100), move || {
                            if let Some(ui) = w2.upgrade() {
                                let g = Social::get(&ui);
                                g.set_signed_in(true);
                                g.set_loaded(true);
                                g.set_sel_kind("friend".into());
                            }
                        });
                        std::mem::forget(keep);
                    }
                    "px" => {
                        let v: Vec<f32> = arg.split(',').filter_map(|x| x.parse().ok()).collect();
                        if v.len() == 2 { World::get(&ui).set_px(v[0]); World::get(&ui).set_py(v[1]); }
                    }
                    _ => {}
                }
                log::info!("tour: {kind} {arg}");
            });
        }
    }
    // Slint follows Windows' "Animation effects" switch and, when it's off, skips every animation in
    // the app. Orbit has its own Reduce motion setting (Settings > Appearance), so keep Slint's motion
    // on; the backend re-reads the Windows switch whenever the window gains focus, hence the timer.
    {
        use i_slint_core::MotionPreference;
        use slint::private_unstable_api::re_exports::WindowInner;
        let keep_motion = |ui: &AppWindow| {
            let ctx = WindowInner::from_pub(ui.window()).context();
            if ctx.motion_preference() == MotionPreference::Reduced {
                ctx.set_motion_preference(MotionPreference::NoPreference);
            }
        };
        keep_motion(&ui);
        let weak = weak.clone();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
            if let Some(ui) = weak.upgrade() {
                keep_motion(&ui);
            }
        });
        std::mem::forget(timer);
    }
    // The interface is zoomed as the window is resized (fit_zoom, from the window's own events). This looks
    // after what they miss: another screen's DPI without a new size, or a size that arrived out of order.
    {
        let weak = weak.clone();
        let timer = slint::Timer::default();
        let mut off = 0;
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
            use slint::platform::WindowEvent;
            use slint::winit_030::WinitWindowAccessor;
            let Some(ui) = weak.upgrade() else { return };
            let Some(size) = ui.window().with_winit_window(|w| w.inner_size()) else { return };
            if size.width < 2 || size.height < 2 {
                return; // minimized
            }
            let zoomed = fit_zoom(ui.window(), size.width, size.height);
            let scale = ui.window().scale_factor();
            let (w, h) = (size.width as f32 / scale, size.height as f32 / scale);
            let wrong = zoomed || (ui.get_now_w() - w).abs() > 1.5 || (ui.get_now_h() - h).abs() > 1.5;
            off = if wrong { off + 1 } else { 0 };
            // Twice in a row: not just a resize that's still going on.
            if zoomed || off >= 2 {
                ui.window().dispatch_event(WindowEvent::Resized { size: slint::LogicalSize::new(w, h) });
            }
        });
        std::mem::forget(timer);
    }
    // Keep the resize edges honest when Windows maximizes or restores the window (Win+Up, snap).
    {
        let weak = weak.clone();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), move || {
            if let Some(ui) = weak.upgrade() {
                let m = ui.window().is_maximized();
                if ui.get_maximized_now() != m {
                    ui.set_maximized_now(m);
                }
            }
        });
        std::mem::forget(timer);
    }
    {
        let weak = weak.clone();
        shell.on_close_window(move || {
            if weak.upgrade().is_none_or(|ui| servers::may_close(&ui)) {
                let _ = slint::quit_event_loop();
            }
        });
    }
    // Alt+F4, and Close in the taskbar
    {
        let weak = weak.clone();
        ui.window().on_close_requested(move || match weak.upgrade() {
            Some(ui) if !servers::may_close(&ui) => slint::CloseRequestResponse::KeepWindowShown,
            _ => slint::CloseRequestResponse::HideWindow,
        });
    }

    // Ready: the splash fades once the first frame of the lobby is there.
    let weak2 = weak.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(350), move || {
        if let Some(ui) = weak2.upgrade() {
            Shell::get(&ui).set_ready(true);
        }
    });

    ui.run().expect("event loop");
    log::info!("closed");
}

/// Scales the whole interface up on big windows and big screens. The layout is designed for 1280x800 (in the
/// monitor's own DPI); past that everything zooms together, up to 160%, in 5% steps, by giving the window a larger
/// scale factor. Runs just before Slint takes in the new size, so the two always belong together. Says if it changed.
pub fn fit_zoom(window: &slint::Window, width: u32, height: u32) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    let dpi = window.with_winit_window(|w| w.scale_factor() as f32).unwrap_or(0.0);
    if width < 2 || height < 2 || dpi <= 0.0 {
        return false; // minimized
    }
    let zoom = (width as f32 / dpi / 1280.0).min(height as f32 / dpi / 800.0).clamp(1.0, 1.6);
    let want = dpi * (zoom * 20.0).round() / 20.0;
    if (window.scale_factor() - want).abs() <= 0.001 {
        return false;
    }
    window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: want });
    true
}

thread_local! {
    static WEAK: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

fn ctx_weak() -> slint::Weak<AppWindow> {
    WEAK.with(|w| w.borrow().clone().unwrap_or_default())
}

/// Physical memory in MiB (for memory sliders).
pub fn total_memory_mb() -> u64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            length: u32,
            load: u32,
            total_phys: u64,
            avail_phys: u64,
            total_page: u64,
            avail_page: u64,
            total_virtual: u64,
            avail_virtual: u64,
            avail_ext: u64,
        }
        extern "system" {
            fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
        }
        let mut status = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, avail_phys: 0, total_page: 0, avail_page: 0, total_virtual: 0, avail_virtual: 0, avail_ext: 0 };
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            return status.total_phys / 1024 / 1024;
        }
    }
    16384
}

#[cfg(test)]
mod tests {
    /// White and gray text has to stay readable on glass all year, whatever picture is behind it.
    #[test]
    fn glass_is_never_bright() {
        for december in [false, true] {
            let (_, blurred) = super::backgrounds(december);
            let brightest = blurred.as_slice().iter().map(|p| super::luma([p.r, p.g, p.b, p.a])).fold(0.0, f32::max);
            assert!(brightest > 40.0 && brightest < 90.0, "december {december}: {brightest}");
        }
    }
}
