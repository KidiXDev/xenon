use crate::engine::Target;
use crate::geometry::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetSystemMetrics, GetWindowRect, IsIconic, IsWindow, MONITORINFOF_PRIMARY,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Window(isize),
    Monitor(isize),
    Scaled { game: isize, scaling: isize },
}

impl Source {
    pub fn resolve(target: Target) -> Result<Self, String> {
        match target {
            Target::Hwnd(raw) if is_window(raw) => Ok(Self::Window(raw)),
            Target::Hwnd(_) => Err("the game window does not exist".into()),
            Target::Monitor(index) => monitors()
                .get(index as usize)
                .map(|monitor| Self::Monitor(monitor.0 as isize))
                .ok_or_else(|| format!("there is no monitor {index}")),
        }
    }

    pub fn exists(self) -> bool {
        match self {
            Self::Window(raw) | Self::Scaled { game: raw, .. } => is_window(raw),
            Self::Monitor(raw) => monitor_info(monitor(raw)).is_some(),
        }
    }

    pub fn is_minimized(self) -> bool {
        matches!(self, Self::Window(raw) | Self::Scaled { game: raw, .. } if is_minimized(raw))
    }

    pub fn bounds(self) -> Option<Rect> {
        match self {
            Self::Window(raw) => frame_bounds(raw),
            Self::Monitor(raw) => monitor_rect(raw),
            Self::Scaled { scaling, .. } => frame_bounds(scaling),
        }
    }

    pub fn area(self) -> Option<Rect> {
        match self {
            Self::Window(raw) => client_rect(raw),
            Self::Monitor(raw) => monitor_rect(raw),
            Self::Scaled { game, scaling } => {
                super::magpie::read(scaling, game).map(|scaled| scaled.dest)
            }
        }
    }

    pub fn gone_message(self) -> &'static str {
        match self {
            Self::Window(_) | Self::Scaled { .. } => "the game window was closed",
            Self::Monitor(_) => "the monitor was disconnected",
        }
    }
}

pub fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

pub fn monitor(raw: isize) -> HMONITOR {
    HMONITOR(raw as *mut core::ffi::c_void)
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }
        .as_bool()
        .then_some(info)
}

fn monitor_rect(raw: isize) -> Option<Rect> {
    monitor_info(monitor(raw))
        .map(|info| rect(info.rcMonitor))
        .filter(|bounds| !bounds.is_empty())
}

fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        list: LPARAM,
    ) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(monitor) };
        BOOL::from(true)
    }
    let mut list: Vec<HMONITOR> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut list as *mut _ as isize),
        )
    };
    let is_primary = |monitor: &HMONITOR| {
        monitor_info(*monitor).is_some_and(|info| info.dwFlags & MONITORINFOF_PRIMARY != 0)
    };
    list.sort_by_key(|monitor| !is_primary(monitor));
    list
}

fn rect(value: RECT) -> Rect {
    Rect::new(value.left, value.top, value.right, value.bottom)
}

pub fn init_process_dpi_awareness() {
    // Fails harmlessly if the manifest or an earlier call already set it.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn init_thread_dpi_awareness() {
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn is_window(raw: isize) -> bool {
    unsafe { IsWindow(Some(hwnd(raw))) }.as_bool()
}

pub fn is_minimized(raw: isize) -> bool {
    unsafe { IsIconic(hwnd(raw)) }.as_bool()
}

pub fn frame_bounds(raw: isize) -> Option<Rect> {
    let mut value = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd(raw),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut value as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        unsafe { GetWindowRect(hwnd(raw), &mut value) }.ok()?;
    }
    Some(rect(value)).filter(|bounds| !bounds.is_empty())
}

pub fn client_rect(raw: isize) -> Option<Rect> {
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd(raw), &mut client) }.ok()?;
    let mut origin = POINT::default();
    if !unsafe { ClientToScreen(hwnd(raw), &mut origin) }.as_bool() {
        return None;
    }
    Some(Rect::new(
        origin.x,
        origin.y,
        origin.x + client.right,
        origin.y + client.bottom,
    ))
    .filter(|client| !client.is_empty())
}

pub fn virtual_desktop() -> Rect {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        Rect::new(
            left,
            top,
            left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}
