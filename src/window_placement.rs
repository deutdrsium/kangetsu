//! Win32 owns the desktop coordinates. GTK owns the normal content size.
use std::collections::HashMap;

use gtk::{
    gdk,
    glib::{self, translate::ToGlibPtr},
    prelude::*,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
        MONITORINFOEXW, MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            GetWindowRect, IsIconic, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
        },
    },
};

use crate::{Window, ui::SETTINGS};

const LAST_MONITOR: &str = "window-monitor";
const PLACEMENTS: &str = "window-placements";
type Placements = HashMap<String, (i32, i32, i32, i32)>;

pub fn hwnd(surface: &gdk::Surface) -> HWND {
    unsafe extern "C" {
        fn gdk_win32_surface_get_handle(surface: *mut gdk::ffi::GdkSurface) -> HWND;
    }
    // GDK owns this handle for the lifetime of the mapped surface.
    unsafe { gdk_win32_surface_get_handle(surface.to_glib_none().0) }
}

struct Monitor {
    device: String,
    work: RECT,
    scale: f64,
    primary: bool,
}

fn monitor(handle: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let (mut x, mut y) = (0, 0);
    unsafe {
        // cbSize requests the full extended structure, including szDevice.
        GetMonitorInfoW(handle, (&raw mut info).cast()).ok().ok()?;
        GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y).ok()?;
    }
    Some(Monitor {
        device: String::from_utf16_lossy(&info.szDevice)
            .trim_end_matches('\0')
            .into(),
        work: info.monitorInfo.rcWork,
        scale: x as f64 / 96.0,
        primary: info.monitorInfo.dwFlags & 1 != 0,
    })
}

pub fn save(window: &Window) -> Result<(), glib::BoolError> {
    let Some(surface) = window.surface() else {
        return Ok(());
    };
    let handle = hwnd(&surface);
    let Some(display) = monitor(unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) })
    else {
        return Ok(());
    };
    SETTINGS.set_string(LAST_MONITOR, &display.device)?;
    // Never replace the restore rectangle with fullscreen, maximized or iconic bounds.
    if window.is_fullscreen() || window.is_maximized() || unsafe { IsIconic(handle) }.as_bool() {
        return Ok(());
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(handle, &mut rect) }.is_ok() {
        let x = ((rect.left - display.work.left) as f64 / display.scale).round() as i32;
        let y = ((rect.top - display.work.top) as f64 / display.scale).round() as i32;
        let (w, h) = window.default_size();
        let mut saved = SETTINGS.get::<Placements>(PLACEMENTS);
        saved.insert(display.device, (x, y, w, h));
        SETTINGS.set(PLACEMENTS, saved)?;
    }
    Ok(())
}

pub struct Placement(Option<(Monitor, i32, i32)>);

pub fn prepare(window: &Window) -> Placement {
    unsafe extern "system" fn collect(
        handle: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM,
    ) -> windows::core::BOOL {
        if let Some(display) = monitor(handle) {
            // EnumDisplayMonitors calls this synchronously with our local Vec.
            unsafe { &mut *(data.0 as *mut Vec<Monitor>) }.push(display);
        }
        true.into()
    }
    let mut monitors = Vec::<Monitor>::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&raw mut monitors as isize),
        );
    }
    let last = SETTINGS.string(LAST_MONITOR);
    let (w, h) = SETTINGS.window_dismension();
    let initial = if w <= 500 && h <= 350 {
        (1100, 740)
    } else {
        (w, h)
    };
    let Some(display) = monitors
        .into_iter()
        .max_by_key(|m| (m.device == last.as_str(), m.primary))
    else {
        window.set_default_size(initial.0, initial.1);
        return Placement(None);
    };
    let saved = SETTINGS.get::<Placements>(PLACEMENTS);
    let previous = saved.get(&display.device).copied();
    let (w, h) = previous.map(|(_, _, w, h)| (w, h)).unwrap_or(initial);
    // Reserve room for CSD shadows. GTK default_size excludes them.
    let available = |pixels| (pixels as f64 / display.scale).floor() as i32 - 50;
    let work = display.work;
    let width = available(work.right - work.left);
    let height = available(work.bottom - work.top);
    let w = w.min(width).max(500);
    let h = h.min(height).max(350);
    window.set_default_size(w, h);
    let (x, y) = previous
        .map(|(x, y, _, _)| (x, y))
        .unwrap_or(((width - w) / 2, (height - h) / 2));
    Placement(Some((display, x, y)))
}

impl Placement {
    pub fn restore(self, window: &Window) {
        let (Some((display, x, y)), Some(surface)) = (self.0, window.surface()) else {
            return;
        };
        let handle = hwnd(&surface);
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(handle, &mut rect) }.is_err() {
            return;
        }
        let position = |offset: i32, start: i32, end: i32, pixels: i32| {
            let size = (pixels as f64 * display.scale / surface.scale()).ceil() as i32;
            let offset = (offset as f64 * display.scale).round() as i32;
            start + offset.clamp(0, (end - start - size).max(0))
        };
        let work = display.work;
        let x = position(x, work.left, work.right, rect.right - rect.left);
        let y = position(y, work.top, work.bottom, rect.bottom - rect.top);
        // Let GDK resize the surface on WM_DPICHANGED.
        unsafe {
            let _ = SetWindowPos(
                handle,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
}
