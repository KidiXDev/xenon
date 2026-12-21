use super::window::hwnd;
use crate::geometry::Rect;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GWL_EXSTYLE, GetCursorPos, GetPropW, GetWindowLongPtrW, IsWindow,
    WS_EX_TRANSPARENT,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("Window_Magpie_967EB565-6F73-4E94-AE53-00CC42592A22");
const CURSOR_POLL: Duration = Duration::from_millis(4);
const CURSOR_SLACK: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scaling {
    pub window: isize,
    pub src: Rect,
    pub dest: Rect,
}

fn prop(window: isize, name: PCWSTR) -> isize {
    unsafe { GetPropW(hwnd(window), name) }.0 as isize
}

fn rect(window: isize, names: [PCWSTR; 4]) -> Rect {
    let [left, top, right, bottom] = names.map(|name| prop(window, name) as i32);
    Rect::new(left, top, right, bottom)
}

pub fn find(game: isize) -> Option<isize> {
    let mut after = None;
    loop {
        let window = unsafe { FindWindowExW(None, after, CLASS, PCWSTR::null()) }.ok()?;
        if prop(window.0 as isize, w!("Magpie.SrcHWND")) == game {
            return Some(window.0 as isize);
        }
        after = Some(window);
    }
}

pub fn read(window: isize, game: isize) -> Option<Scaling> {
    if !unsafe { IsWindow(Some(hwnd(window))) }.as_bool()
        || prop(window, w!("Magpie.SrcHWND")) != game
    {
        return None;
    }
    let src = rect(
        window,
        [
            w!("Magpie.SrcLeft"),
            w!("Magpie.SrcTop"),
            w!("Magpie.SrcRight"),
            w!("Magpie.SrcBottom"),
        ],
    );
    let dest = rect(
        window,
        [
            w!("Magpie.DestLeft"),
            w!("Magpie.DestTop"),
            w!("Magpie.DestRight"),
            w!("Magpie.DestBottom"),
        ],
    );
    (!src.is_empty() && !dest.is_empty()).then_some(Scaling { window, src, dest })
}

pub fn scaling_for(game: isize) -> Option<Scaling> {
    find(game).and_then(|window| read(window, game))
}

fn cursor() -> Option<(i32, i32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    Some((point.x, point.y))
}

impl Scaling {
    pub fn has_cursor(&self) -> bool {
        let style = unsafe { GetWindowLongPtrW(hwnd(self.window), GWL_EXSTYLE) } as u32;
        style & WS_EX_TRANSPARENT.0 != 0 && cursor().is_some_and(|point| self.src.contains(point))
    }
}

pub fn wait_for_cursor(target: (i32, i32), timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cursor().is_some_and(|(x, y)| {
            (x - target.0).abs() <= CURSOR_SLACK && (y - target.1).abs() <= CURSOR_SLACK
        }) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(CURSOR_POLL);
    }
}
