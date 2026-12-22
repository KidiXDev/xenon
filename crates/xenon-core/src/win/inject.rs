use super::magpie;
use super::window::{self, Source};
use crate::config::InputMode;
use crate::engine::Target;
use crate::geometry::{self, Rect};
use crate::input::{InputEvent, InputSink};
use crate::protocol::MouseButton;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, PostMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

const MK_LBUTTON: usize = 0x0001;
const MK_RBUTTON: usize = 0x0002;
const MK_MBUTTON: usize = 0x0010;

const FOREGROUND_RETRY: Duration = Duration::from_millis(500);
const MAGPIE_CAPTURE_WAIT: Duration = Duration::from_millis(50);

pub struct WindowsInput {
    source: Option<Source>,
    mode: InputMode,
    follow_magpie: bool,
    thread_ready: bool,
    last_focus_try: Option<Instant>,
    held_mk: usize,
}

impl WindowsInput {
    pub fn new(target: Target, mode: InputMode, follow_magpie: bool) -> Self {
        Self {
            source: Source::resolve(target).ok(),
            mode,
            follow_magpie,
            thread_ready: false,
            last_focus_try: None,
            held_mk: 0,
        }
    }

    fn client(&self) -> Option<Rect> {
        self.source?.area()
    }

    fn focus(&mut self) {
        let raw = match self.source {
            Some(Source::Window(raw) | Source::Scaled { game: raw, .. }) => raw,
            _ => return,
        };
        let target = window::hwnd(raw);
        if unsafe { GetForegroundWindow() } == target {
            return;
        }
        if self
            .last_focus_try
            .is_some_and(|time| time.elapsed() < FOREGROUND_RETRY)
        {
            return;
        }
        self.last_focus_try = Some(Instant::now());
        unsafe {
            if window::is_minimized(raw) {
                let _ = ShowWindow(target, SW_RESTORE);
            }
            if !SetForegroundWindow(target).as_bool() {
                log::debug!("Windows refused to bring the game to the front");
            }
        }
    }

    fn send(inputs: &[INPUT]) {
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            log::debug!("SendInput was blocked (UIPI or secure desktop)");
        }
    }

    fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn absolute_move((px, py): (i32, i32)) -> INPUT {
        let (ax, ay) = geometry::to_absolute(window::virtual_desktop(), px, py);
        Self::mouse(
            ax,
            ay,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )
    }

    fn magpie(&self) -> Option<magpie::Scaling> {
        match self.source? {
            Source::Window(game) if self.follow_magpie => magpie::scaling_for(game),
            _ => None,
        }
    }

    fn move_input(&self, x: f32, y: f32) -> Option<INPUT> {
        if let Some(scaling) = self.magpie() {
            let (game, picture) = geometry::magpie_points(scaling.src, scaling.dest, x, y);
            if !scaling.has_cursor() {
                Self::send(&[Self::absolute_move(picture)]);
                if !magpie::wait_for_cursor(game, MAGPIE_CAPTURE_WAIT) {
                    log::debug!("Magpie did not take the cursor, placing it on the game");
                }
            }
            return Some(Self::absolute_move(game));
        }
        Some(Self::absolute_move(geometry::to_screen(
            self.client()?,
            x,
            y,
        )))
    }

    fn send_input(&mut self, event: InputEvent) {
        match event {
            InputEvent::MouseMove { x, y } => {
                if let Some(movement) = self.move_input(x, y) {
                    Self::send(&[movement]);
                }
            }
            InputEvent::MouseButton { button, down, x, y } => {
                if down {
                    self.focus();
                }
                let Some(movement) = self.move_input(x, y) else {
                    return;
                };
                let flags = match (button, down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                };
                Self::send(&[movement, Self::mouse(0, 0, 0, flags)]);
            }
            InputEvent::Scroll { dx, dy, x, y } => {
                self.focus();
                let Some(movement) = self.move_input(x, y) else {
                    return;
                };
                let mut inputs = vec![movement];
                if dy != 0 {
                    inputs.push(Self::mouse(0, 0, i32::from(dy), MOUSEEVENTF_WHEEL));
                }
                if dx != 0 {
                    inputs.push(Self::mouse(0, 0, i32::from(dx), MOUSEEVENTF_HWHEEL));
                }
                Self::send(&inputs);
            }
            InputEvent::Key { vk, down } => {
                if down {
                    self.focus();
                }
                let mut flags = if down {
                    KEYBD_EVENT_FLAGS(0)
                } else {
                    KEYEVENTF_KEYUP
                };
                if is_extended(vk) {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                Self::send(&[Self::keyboard(vk, scan_code(vk) as u16, flags)]);
            }
        }
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn type_text(&mut self, text: &str) {
        match self.mode {
            InputMode::SendInput => {
                self.focus();
                let inputs: Vec<INPUT> = text
                    .encode_utf16()
                    .flat_map(|unit| {
                        [
                            Self::keyboard(0, unit, KEYEVENTF_UNICODE),
                            Self::keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                        ]
                    })
                    .collect();
                Self::send(&inputs);
            }
            InputMode::PostMessage => {
                for unit in text.encode_utf16() {
                    self.post(WM_CHAR, usize::from(unit), 1);
                }
            }
        }
    }

    fn post(&self, message: u32, wparam: usize, lparam: isize) {
        let Some(Source::Window(raw)) = self.source else {
            return;
        };
        let posted = unsafe {
            PostMessageW(
                Some(window::hwnd(raw)),
                message,
                WPARAM(wparam),
                LPARAM(lparam),
            )
        };
        if let Err(error) = posted {
            log::debug!("PostMessage failed: {error}");
        }
    }

    fn post_message(&mut self, event: InputEvent) {
        let Some(client) = self.client() else {
            return;
        };
        let client_point = |x: f32, y: f32| {
            let (cx, cy) = geometry::to_client(client.width(), client.height(), x, y);
            make_lparam(cx, cy)
        };
        match event {
            InputEvent::MouseMove { x, y } => {
                self.post(WM_MOUSEMOVE, self.held_mk, client_point(x, y));
            }
            InputEvent::MouseButton { button, down, x, y } => {
                let (message, mk) = match (button, down) {
                    (MouseButton::Left, true) => (WM_LBUTTONDOWN, MK_LBUTTON),
                    (MouseButton::Left, false) => (WM_LBUTTONUP, MK_LBUTTON),
                    (MouseButton::Right, true) => (WM_RBUTTONDOWN, MK_RBUTTON),
                    (MouseButton::Right, false) => (WM_RBUTTONUP, MK_RBUTTON),
                    (MouseButton::Middle, true) => (WM_MBUTTONDOWN, MK_MBUTTON),
                    (MouseButton::Middle, false) => (WM_MBUTTONUP, MK_MBUTTON),
                };
                if down {
                    self.held_mk |= mk;
                } else {
                    self.held_mk &= !mk;
                }
                let point = client_point(x, y);
                self.post(WM_MOUSEMOVE, self.held_mk, point);
                self.post(message, self.held_mk, point);
            }
            InputEvent::Scroll { dx, dy, x, y } => {
                // Wheel messages carry screen coordinates.
                let (sx, sy) = geometry::to_screen(client, x, y);
                let point = make_lparam(sx, sy);
                if dy != 0 {
                    self.post(WM_MOUSEWHEEL, wheel_wparam(dy, self.held_mk), point);
                }
                if dx != 0 {
                    self.post(WM_MOUSEHWHEEL, wheel_wparam(dx, self.held_mk), point);
                }
            }
            InputEvent::Key { vk, down } => {
                let scan = scan_code(vk) as isize;
                let extended = if is_extended(vk) { 1 << 24 } else { 0 };
                let lparam = if down {
                    1 | (scan << 16) | extended
                } else {
                    1 | (scan << 16) | extended | (1 << 30) | (1 << 31)
                };
                self.post(
                    if down { WM_KEYDOWN } else { WM_KEYUP },
                    usize::from(vk),
                    lparam,
                );
            }
        }
    }
}

fn make_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as i32 as isize
}

fn wheel_wparam(delta: i16, keys: usize) -> usize {
    ((delta as u16 as usize) << 16) | (keys & 0xffff)
}

fn scan_code(vk: u16) -> u32 {
    unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) }
}

fn is_extended(key: u16) -> bool {
    use crate::input::vk::{
        APPS, DELETE, DIVIDE, DOWN, INSERT, LWIN, NUMLOCK, PRIOR, RCONTROL, RMENU, SNAPSHOT,
    };
    matches!(
        key,
        PRIOR..=DOWN | SNAPSHOT | INSERT | DELETE | LWIN..=APPS | DIVIDE | NUMLOCK | RCONTROL | RMENU
    )
}

impl WindowsInput {
    fn ready(&mut self) -> bool {
        if !self.thread_ready {
            window::init_thread_dpi_awareness();
            self.thread_ready = true;
        }
        self.source.is_some_and(Source::exists)
    }
}

impl InputSink for WindowsInput {
    fn inject(&mut self, event: InputEvent) {
        if !self.ready() {
            return;
        }
        match self.mode {
            InputMode::SendInput => self.send_input(event),
            InputMode::PostMessage => self.post_message(event),
        }
    }

    fn text(&mut self, text: &str) {
        if self.ready() {
            self.type_text(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetWindowTextW, MSG, PM_REMOVE,
        PeekMessageW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    #[test]
    #[ignore = "creates a hidden Win32 edit window"]
    fn posted_text_arrives_as_unicode_characters() {
        let edit = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let mut input =
            WindowsInput::new(Target::Hwnd(edit.0 as isize), InputMode::PostMessage, false);
        input.text("名前はユキ😀!");
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, Some(edit), 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&message) };
        }
        let mut buffer = [0u16; 64];
        let length = unsafe { GetWindowTextW(edit, &mut buffer) } as usize;
        unsafe { DestroyWindow(edit).unwrap() };
        assert_eq!(String::from_utf16_lossy(&buffer[..length]), "名前はユキ😀!");
    }
}
