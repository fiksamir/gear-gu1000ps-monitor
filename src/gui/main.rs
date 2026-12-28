//! `gear-ups-gui`: tray icon and window for the GearUps service.
//! `--tray` starts with the window hidden (used by autostart).

#![windows_subsystem = "windows"]

mod app;
mod backend;
mod chart;
mod diagram;
mod inverter;
mod supply;
mod theme;
mod tray;

use std::ptr::null;
use std::sync::Arc;

use eframe::egui;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowPlacement, IsIconic, IsWindowVisible, SetForegroundWindow,
    SetWindowPlacement, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
    WINDOWPLACEMENT, WM_ENDSESSION,
};

use gear_ups::winutil::wide;

const TITLE: &str = "ДБЖ GEAR";

/// Passed to the new window after an update: the old one is still quitting.
pub const AFTER_UPDATE: &str = "--after-update";

/// Returns false if another copy is already running (and brings it up).
/// After an update it first waits for the old copy to quit.
fn single_instance() -> bool {
    let name = wide("Local\\GearUpsGui");
    let tries = if std::env::args().any(|a| a == AFTER_UPDATE) {
        100
    } else {
        1
    };
    for i in 0..tries {
        // The handle is intentionally leaked while this copy runs.
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return true;
        }
        if i + 1 < tries {
            unsafe { CloseHandle(handle) };
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    show_window(true);
    false
}

/// Shows (and restores) the main window through Win32. Works from any
/// thread and while eframe is not drawing because the window is hidden.
/// With `activate` false it does not take focus (e.g. from a game).
pub fn show_window(activate: bool) {
    let title = wide(TITLE);
    let hwnd = unsafe { FindWindowW(null(), title.as_ptr()) };
    if hwnd.is_null() {
        return;
    }
    unsafe {
        if activate {
            ShowWindow(hwnd, SW_SHOW);
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        } else {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

/// Hides the main window to the tray through Win32. Must match
/// `show_window`: winit does not see Win32 visibility changes, so after one
/// it skips `ViewportCommand::Visible(false)` as already hidden.
pub fn hide_window() {
    let title = wide(TITLE);
    let hwnd = unsafe { FindWindowW(null(), title.as_ptr()) };
    if !hwnd.is_null() {
        unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

/// Centers the main window in the primary monitor's work area unless it is
/// already on that monitor, and shows it there without taking focus.
/// Works through the window placement, so a minimized, maximized or hidden
/// window also comes back on the primary monitor in its normal size: moving
/// the minimized or maximized rectangle would not.
pub fn move_to_primary_monitor() {
    let title = wide(TITLE);
    let hwnd = unsafe { FindWindowW(null(), title.as_ptr()) };
    if hwnd.is_null() {
        return;
    }
    unsafe {
        // For a minimized window this is the monitor of its normal position.
        let current = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if current == primary {
            return;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetMonitorInfoW(primary, &mut info) == 0 || GetWindowPlacement(hwnd, &mut wp) == 0 {
            return;
        }
        // rcNormalPosition is in workspace coordinates, whose origin is the
        // top-left corner of the primary monitor's work area.
        let work = info.rcWork;
        let r = wp.rcNormalPosition;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let x = ((work.right - work.left - w) / 2).max(0);
        let y = ((work.bottom - work.top - h) / 2).max(0);
        wp.rcNormalPosition = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        wp.showCmd = SW_SHOWNOACTIVATE as u32;
        wp.flags = 0;
        SetWindowPlacement(hwnd, &wp);
    }
}

/// True when the main window is on screen (shown and not minimized), so
/// animation frames are worth drawing.
pub fn window_on_screen() -> bool {
    let title = wide(TITLE);
    let hwnd = unsafe { FindWindowW(null(), title.as_ptr()) };
    !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
}

/// Makes the process exit as soon as Windows ends the session. Left to
/// winit, it keeps running after WM_ENDSESSION and Windows waits 5 s for it
/// before shutting down. Must be called on the thread that owns the window.
fn exit_on_session_end() {
    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_ENDSESSION && wparam != 0 {
            std::process::exit(0);
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }
    let title = wide(TITLE);
    let hwnd = unsafe { FindWindowW(null(), title.as_ptr()) };
    if !hwnd.is_null() {
        unsafe { SetWindowSubclass(hwnd, Some(proc), 1, 0) };
    }
}

fn main() -> eframe::Result<()> {
    if !single_instance() {
        return Ok(());
    }
    let start_hidden = std::env::args().any(|a| a == "--tray");
    let icon = egui::IconData {
        rgba: tray::icon_rgba(tray::Level::Ok, 64),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([1100.0, 830.0])
            .with_min_inner_size([720.0, 520.0])
            .with_icon(Arc::new(icon))
            .with_visible(!start_hidden),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|cc| {
            exit_on_session_end();
            theme::apply(&cc.egui_ctx);
            let view = backend::spawn_poller(cc.egui_ctx.clone());
            Ok(Box::new(app::GuiApp::new(cc, view, start_hidden)))
        }),
    )
}
