//! The window's own corners: rounded by Windows 11 (smooth, with its shadow, and square by itself while
//! maximized or snapped), or square when the player chose that in Settings. Elsewhere there's no choice.

#[cfg(windows)]
use slint::{ComponentHandle, Global};

use crate::AppWindow;
#[cfg(windows)]
use crate::Prefs;

/// Applies the choice as soon as the window exists, and tells Settings whether there is one to make.
pub fn apply(ui: &AppWindow, square: bool) {
    #[cfg(windows)]
    {
        use slint::winit_030::WinitWindowAccessor;
        let weak = ui.as_weak();
        let _ = slint::spawn_local(async move {
            let Some(ui) = weak.upgrade() else { return };
            if ui.window().winit_window().await.is_err() {
                return;
            }
            let can = set(ui.window(), square);
            Prefs::get(&ui).set_corners_choice(can);
        });
    }
    #[cfg(not(windows))]
    let _ = (ui, square);
}

/// False on Windows 10, which has no rounded windows.
#[cfg(windows)]
fn set(window: &slint::Window, square: bool) -> bool {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND};
    let Some(hwnd) = crate::drag::handle(window) else { return false };
    let wanted = if square { DWMWCP_DONOTROUND } else { DWMWCP_ROUND };
    // SAFETY: the window is ours and alive, and the value is as long as we say.
    let done = unsafe { DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &wanted as *const _ as *const _, size_of_val(&wanted) as u32) };
    if let Err(e) = &done {
        log::info!("window corners: {e}");
    }
    done.is_ok()
}
