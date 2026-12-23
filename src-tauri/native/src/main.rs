//! Orbit Launcher's native front end (Slint), driven by the same Rust backend as the Tauri app.
//! No web view. Each area lives in its own module and wires its own globals in `init`:
//! lobby (Play page), friends, account, settings, discover, instance_page, create, news.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod art;
mod create;
mod ctx;
mod discover;
mod friends;
mod gpu;
mod instance_page;
mod lobby;
mod news;
mod settings;
mod wardrobe;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use orbit_launcher_lib::state::Host;
use slint::{Global, ComponentHandle, Image};

slint::include_modules!();

static MEADOW: &[u8] = include_bytes!("../../../src/assets/alpine-meadow.jpg");
static SNOW_DUSK: &[u8] = include_bytes!("../../../src/assets/festive/snow-dusk.jpg");

/// The world and a softly blurred copy of it, which glass shows through.
fn backgrounds(december: bool) -> (ctx::Pixels, ctx::Pixels) {
    let sharp = ctx::decode(if december { SNOW_DUSK } else { MEADOW });
    let small = image::imageops::resize(&sharp, 480, (480 * sharp.height() / sharp.width().max(1)).max(1), image::imageops::FilterType::Triangle);
    let mut blurred = image::imageops::fast_blur(&small, 7.0);
    // Glass lifts what's behind it a little.
    for p in blurred.pixels_mut() {
        for c in 0..3 {
            p[c] = (p[c] as f32 * 1.06).min(255.0) as u8;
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
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("native.log")) {
        if log::set_boxed_logger(Box::new(FileLog(Mutex::new(file)))).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    }
}

fn main() {
    #[cfg(debug_assertions)]
    wardrobe::debug_shots();
    let paths = orbit_launcher_lib::paths();
    start_logging(&paths.root);
    log::info!("Orbit Launcher (native) {} starting", env!("CARGO_PKG_VERSION"));
    // the graphics the player chose (before the window, so the drivers see it)
    gpu::apply_saved(&paths.root);

    let ui = AppWindow::new().expect("window");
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
        let event = event.to_string();
        let _ = emit_weak.upgrade_in_event_loop(move |ui| ctx::fire_event(&ui, &event, &payload));
    });

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
    let host = {
        let _guard = rt.enter();
        match orbit_launcher_lib::native_host(paths, emit) {
            Ok(host) => host,
            Err(error) => {
                log::error!("failed to start: {error}");
                eprintln!("Orbit Launcher failed to start: {error}");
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
    settings::init(&app, &ui);
    discover::init(&app, &ui);
    instance_page::init(&app, &ui);
    create::init(&app, &ui);
    news::init(&app, &ui);
    wardrobe::init(&app, &ui);

    // ---------- the window itself ----------
    {
        let weak = weak.clone();
        shell.on_drag(move || {
            use slint::winit_030::WinitWindowAccessor;
            // Automated screenshot runs set this so a synthetic click can never start a real,
            // cursor-following window drag.
            if std::env::var_os("ORBIT_NATIVE_NO_DRAG").is_some() {
                log::info!("window drag requested (ignored in test mode)");
                return;
            }
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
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
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_resize_window(d);
                });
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
    // Scale the whole interface up on big windows and big screens. The layout is designed for
    // 1280x800 (in the monitor's own DPI); past that everything zooms together, up to 160%, in 5%
    // steps, by giving the window a larger scale factor.
    {
        let weak = weak.clone();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(120), move || {
            use slint::winit_030::WinitWindowAccessor;
            let Some(ui) = weak.upgrade() else { return };
            let Some((pw, ph, dpi)) = ui.window().with_winit_window(|w| {
                let s = w.inner_size();
                (s.width as f32, s.height as f32, w.scale_factor() as f32)
            }) else {
                return;
            };
            if pw < 2.0 || ph < 2.0 || dpi <= 0.0 {
                return; // minimized
            }
            let zoom = ((pw / dpi / 1280.0).min(ph / dpi / 800.0)).clamp(1.0, 1.6);
            let zoom = (zoom * 20.0).round() / 20.0;
            let want = dpi * zoom;
            if (ui.window().scale_factor() - want).abs() > 0.001 {
                use slint::platform::WindowEvent;
                ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: want });
                ui.window().dispatch_event(WindowEvent::Resized { size: slint::LogicalSize::new(pw / want, ph / want) });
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
    shell.on_close_window(|| {
        let _ = slint::quit_event_loop();
    });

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
