//! Which graphics the launcher draws with, on PCs that have two: the one built into the processor
//! (integrated: less power, longer battery) or the graphics card (dedicated: smoother).
//!
//! Two ways of asking, both set at start-up before the window opens:
//! - the NVIDIA and AMD drivers read `NvOptimusEnablement` / `AmdPowerXpressRequestHighPerformance`
//!   from the exe when the graphics start (1: the card, 0: built-in; build.rs exports them), and
//! - Windows' own per-program choice (Settings > System > Display > Graphics), which it uses from the
//!   next start. The game's own choice is separate (Settings > Game > "Use the fast graphics card").
//!
//! The choice is the player's, saved as `"gpu": "dedicated" | "integrated"` in native-settings.json;
//! with nothing saved, the card is used. A PC with one kind of graphics is never asked.

use std::path::Path;

#[cfg(windows)]
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static mut NvOptimusEnablement: u32 = 1;
#[cfg(windows)]
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static mut AmdPowerXpressRequestHighPerformance: u32 = 1;

/// The two kinds of graphics on this PC, by name.
#[derive(Clone, Debug)]
pub struct Gpus {
    pub integrated: String,
    pub dedicated: String,
}

/// The player's saved choice: Some(true) the card, Some(false) built-in, None not asked yet.
pub fn saved(root: &Path) -> Option<bool> {
    let json: serde_json::Value = std::fs::read(root.join("native-settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok())?;
    match json.get("gpu")?.as_str()? {
        "dedicated" => Some(true),
        "integrated" => Some(false),
        _ => None,
    }
}

/// Before the window opens: ask for the saved choice (the card when there's none). The drivers may
/// read their value before this runs; Windows' own choice covers the next start either way.
pub fn apply_saved(root: &Path) {
    let choice = saved(root);
    #[cfg(windows)]
    if choice == Some(false) {
        // SAFETY: written once, on the main thread, before any graphics start or other threads read them.
        unsafe {
            NvOptimusEnablement = 0;
            AmdPowerXpressRequestHighPerformance = 0;
        }
    }
    if let Some(dedicated) = choice {
        if let Ok(exe) = std::env::current_exe() {
            orbit_launcher_lib::core::gpu::set_program_gpu(&exe, dedicated);
        }
    }
    log::info!("graphics: {}", match choice { Some(true) => "dedicated (chosen)", Some(false) => "integrated (chosen)", None => "dedicated (default)" });
}

/// The built-in and the card, when this PC has both; None with one kind (or none Windows can name).
/// Every graphics adapter Windows lists (not its software one): with two or more, the one with the most
/// memory of its own is the card and the one with the least is the built-in. (Not Windows' "power saving"
/// and "high performance" picks: once Orbit has a choice saved there, both answer with the chosen one.)
pub fn detect() -> Option<Gpus> {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
        let mut found: Vec<(usize, String)> = Vec::new();
        // SAFETY: plain DXGI calls; the factory and adapters are released when dropped.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let Ok(d) = adapter.GetDesc1() else { continue };
                // skip Windows' software renderer
                if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || d.VendorId == 0x1414 {
                    continue;
                }
                let len = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
                let name = String::from_utf16_lossy(&d.Description[..len]).trim().to_string();
                // the same card can be listed more than once (one per screen it drives)
                if !found.iter().any(|(_, n)| *n == name) {
                    found.push((d.DedicatedVideoMemory, name));
                }
            }
        }
        if found.len() < 2 {
            return None;
        }
        found.sort_by_key(|(memory, _)| *memory);
        let integrated = found.first()?.1.clone();
        let dedicated = found.last()?.1.clone();
        Some(Gpus { integrated, dedicated })
    }
    #[cfg(not(windows))]
    None
}

/// Which graphics the window really draws with (OpenGL's own name for it): written to the log once,
/// and shown in Settings. (A screen plugged into the graphics card can make Windows draw with the card
/// whatever was chosen.)
pub fn log_renderer(ui: &crate::AppWindow) {
    use slint::{ComponentHandle, Global};
    let done = std::cell::Cell::new(false);
    let weak = ui.as_weak();
    // Test-only: ORBIT_NATIVE_FRAMES=1 logs, twice a second, how many frames were drawn and the longest
    // waits between them, for checking that motion is smooth.
    let mut frames = std::env::var_os("ORBIT_NATIVE_FRAMES").map(|_| FrameLog::default());
    let _ = ui.window().set_rendering_notifier(move |state, api| {
        if let Some(f) = &mut frames {
            f.note(&state);
        }
        if done.get() || !matches!(state, slint::RenderingState::RenderingSetup | slint::RenderingState::BeforeRendering) {
            return;
        }
        done.set(true);
        if let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api {
            let f = get_proc_address(c"glGetString");
            if f.is_null() {
                return;
            }
            // SAFETY: glGetString from the window's own current context; GL_RENDERER is a static string.
            let name = unsafe {
                let get: extern "system" fn(u32) -> *const std::ffi::c_char = std::mem::transmute(f);
                let p = get(0x1F01);
                if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            log::info!("graphics: drawing with {name}");
            // "NVIDIA GeForce RTX 4050 Laptop GPU/PCIe/SSE2" -> the card's name
            let short = name.split('/').next().unwrap_or("").trim().to_string();
            let _ = weak.upgrade_in_event_loop(move |ui| crate::Prefs::get(&ui).set_gpu_now(short.into()));
        }
    });
}

/// Start Orbit again (to switch graphics), then leave.
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        if std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn().is_ok() {
            std::process::exit(0);
        }
    }
}

/// New pictures of the player shown (for the test log above).
pub static PLAYER_FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[derive(Default)]
struct FrameLog {
    since: Option<std::time::Instant>,
    last: Option<std::time::Instant>,
    began: Option<std::time::Instant>,
    gaps: Vec<f32>,
    draws: Vec<f32>,
}

impl FrameLog {
    fn note(&mut self, state: &slint::RenderingState) {
        let now = std::time::Instant::now();
        match state {
            slint::RenderingState::BeforeRendering => {
                self.began = Some(now);
                if let Some(l) = self.last {
                    self.gaps.push((now - l).as_secs_f32() * 1000.0);
                }
                self.last = Some(now);
            }
            slint::RenderingState::AfterRendering => {
                if let Some(b) = self.began.take() {
                    self.draws.push((now - b).as_secs_f32() * 1000.0);
                }
                let since = *self.since.get_or_insert(now);
                if (now - since).as_millis() >= 500 {
                    self.gaps.sort_by(|a, b| b.total_cmp(a));
                    self.draws.sort_by(|a, b| b.total_cmp(a));
                    let top = |v: &[f32]| v.iter().take(4).map(|x| format!("{x:.0}")).collect::<Vec<_>>().join(" ");
                    log::info!("frames: {} ({} of the player) in {} ms; longest waits {} ms; longest draws {} ms", self.gaps.len(), PLAYER_FRAMES.swap(0, std::sync::atomic::Ordering::Relaxed), (now - since).as_millis(), top(&self.gaps), top(&self.draws));
                    self.gaps.clear();
                    self.draws.clear();
                    self.since = Some(now);
                }
            }
            _ => {}
        }
    }
}
