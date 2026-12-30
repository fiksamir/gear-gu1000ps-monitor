//! Window messages of the main window that winit gets wrong.

use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IsIconic, PostMessageW, SetWindowPos, SIZE_RESTORED,
    SWP_NOACTIVATE, SWP_NOZORDER, WM_APP, WM_ENDSESSION, WM_SIZE,
};

/// Default and smallest sizes of the window's contents, in points.
pub const SIZE: [f32; 2] = [1100.0, 830.0];
pub const MIN_SIZE: [f32; 2] = [720.0, 520.0];

/// Asks the window to undo a collapse once the current message is done.
const WM_UNCOLLAPSE: u32 = WM_APP + 0x47;

/// Last sound size of the contents, in points.
static WIDTH: AtomicU32 = AtomicU32::new(SIZE[0] as u32);
static HEIGHT: AtomicU32 = AtomicU32::new(SIZE[1] as u32);

/// Hooks the window. Must be called on the thread that owns it.
pub fn hook(hwnd: HWND) {
    unsafe { SetWindowSubclass(hwnd, Some(proc), 1, 0) };
}

unsafe extern "system" fn proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        // Left to winit, the process keeps running after the session ends
        // and Windows waits 5 s for it before shutting down.
        WM_ENDSESSION if wparam != 0 => std::process::exit(0),
        WM_UNCOLLAPSE => {
            unsafe { uncollapse(hwnd) };
            return 0;
        }
        _ => {}
    }
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if msg == WM_SIZE && wparam == SIZE_RESTORED as usize {
        unsafe { check_size(hwnd) };
    }
    result
}

/// Remembers the size of the contents, or asks to bring it back if the
/// window has collapsed. Seen once, after the monitor was replaced: the
/// window was a bare frame around empty contents. Probably winit took the
/// contents of the minimized window for its size when the scale changed,
/// but sending it WM_DPICHANGED while minimized did not reproduce this.
unsafe fn check_size(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            return;
        }
        let mut client: RECT = std::mem::zeroed();
        if GetClientRect(hwnd, &mut client) == 0 {
            return;
        }
        if client.right <= 0 || client.bottom <= 0 {
            PostMessageW(hwnd, WM_UNCOLLAPSE, 0, 0);
            return;
        }
        let scale = scale(hwnd);
        WIDTH.store(
            (client.right as f32 / scale).round() as u32,
            Ordering::Relaxed,
        );
        HEIGHT.store(
            (client.bottom as f32 / scale).round() as u32,
            Ordering::Relaxed,
        );
    }
}

/// Gives a collapsed window its last sound size, in the middle of its
/// monitor. Does not show it if it is hidden in the tray.
unsafe fn uncollapse(hwnd: HWND) {
    unsafe {
        let mut client: RECT = std::mem::zeroed();
        let mut outer: RECT = std::mem::zeroed();
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if IsIconic(hwnd) != 0
            || GetClientRect(hwnd, &mut client) == 0
            || (client.right > 0 && client.bottom > 0)
            || GetWindowRect(hwnd, &mut outer) == 0
            || GetMonitorInfoW(monitor, &mut info) == 0
        {
            return;
        }
        let scale = scale(hwnd);
        let size = |points: &AtomicU32, min: f32, frame: i32, room: i32| {
            let points = (points.load(Ordering::Relaxed) as f32).max(min);
            ((points * scale).round() as i32 + frame).min(room)
        };
        let work = info.rcWork;
        let (room_w, room_h) = (work.right - work.left, work.bottom - work.top);
        let frame_w = outer.right - outer.left - client.right;
        let frame_h = outer.bottom - outer.top - client.bottom;
        let w = size(&WIDTH, MIN_SIZE[0], frame_w, room_w);
        let h = size(&HEIGHT, MIN_SIZE[1], frame_h, room_h);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            work.left + (room_w - w) / 2,
            work.top + (room_h - h) / 2,
            w,
            h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Pixels per point on the window's monitor.
unsafe fn scale(hwnd: HWND) -> f32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 1.0,
        dpi => dpi as f32 / 96.0,
    }
}
