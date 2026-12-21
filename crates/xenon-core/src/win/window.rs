use crate::geometry::Rect;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetSystemMetrics, GetWindowRect, IsIconic, IsWindow, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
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
