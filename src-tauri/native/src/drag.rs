//! Moving and resizing the window by its own title bar and edges (it has no system frame).
//!
//! winit's `drag_window` remembers that a move is going on and only forgets when Windows says it ended. A quick
//! click never starts one, so it never ends, and from then on every drag and resize was ignored. Here Windows
//! gets the same request with nothing to remember, and Slint is told the button is up again whichever way it went
//! (Windows keeps the real release to itself while it moves the window).

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, PostMessageW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
};

pub(crate) fn handle(window: &slint::Window) -> Option<HWND> {
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
            _ => None,
        })
        .flatten()
}

unsafe extern "system" fn after_move(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM, _id: usize, _data: usize) -> LRESULT {
    // For a press on the title bar or an edge this returns when the move or resize is over.
    let result = DefSubclassProc(hwnd, msg, w, l);
    if msg == WM_NCLBUTTONDOWN {
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
    }
    result
}

/// `edge` is "n", "se" and so on, or "" to move the window.
pub fn start(window: &slint::Window, edge: &str) {
    let Some(hwnd) = handle(window) else { return };
    let part = match edge {
        "" => HTCAPTION,
        "n" => HTTOP,
        "s" => HTBOTTOM,
        "e" => HTRIGHT,
        "w" => HTLEFT,
        "ne" => HTTOPRIGHT,
        "nw" => HTTOPLEFT,
        "se" => HTBOTTOMRIGHT,
        _ => HTBOTTOMLEFT,
    };
    // Safety: plain window calls on our own window, from the thread that owns it.
    unsafe {
        // Setting the same one again changes nothing.
        let _ = SetWindowSubclass(hwnd, Some(after_move), 1, 0);
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = ReleaseCapture();
        let point = ((at.y as u16 as u32) << 16 | at.x as u16 as u32) as i32 as isize;
        let _ = PostMessageW(Some(hwnd), WM_NCLBUTTONDOWN, WPARAM(part as usize), LPARAM(point));
    }
}
