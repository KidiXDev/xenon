#![cfg(windows)]

use libxe54::client::{ConnectOptions, Session};
use libxe54::engine::{Engine, EngineOptions, Target};
use libxe54::protocol::{
    self, ClientMessage, MouseButton, PointerAction, ServerMessage, StreamSettings,
};
use libxe54::store::Identity;
use std::ffi::c_void;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GetMessageW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetCursorPos,
    SetForegroundWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_LBUTTONDOWN,
    WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::w;

const WIDTH: i32 = 800;
const HEIGHT: i32 = 600;

static CLICKS: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());

struct Print;

impl log::Log for Print {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Info
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            println!("{} {}", record.level(), record.args());
        }
    }
    fn flush(&self) {}
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xffff) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
            CLICKS.lock().unwrap().push((x, y));
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

struct TestWindow(isize);

const TK_GAME: &str = r#"
import ctypes, json, queue, sys, threading, tkinter as tk
ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
px = ctypes.CDLL(sys.argv[1])
px.px_create.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
px.px_start.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p]
px.px_stop.argtypes = [ctypes.c_void_p]
px.px_get_state.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_int)]
context = ctypes.c_void_p()
px.px_create(None, ctypes.byref(context))
root = tk.Tk()
root.title("Xenon Magpie live game")
root.geometry("800x600+100+100")
canvas = tk.Canvas(root, width=800, height=600, bg="orange", highlightthickness=0)
canvas.pack()
canvas.create_text(400, 300, text="XENON", font=("Arial", 72))
canvas.bind("<Button-1>", lambda event: print("click", event.x, event.y, flush=True))
root.update()
ctypes.windll.user32.GetAncestor.restype = ctypes.c_void_p
hwnd = ctypes.windll.user32.GetAncestor(ctypes.c_void_p(root.winfo_id()), 2)
print("hwnd", hwnd, flush=True)
commands = queue.Queue()
threading.Thread(target=lambda: [commands.put(line.strip()) for line in sys.stdin], daemon=True).start()
def state():
    value = ctypes.c_int()
    px.px_get_state(context, ctypes.byref(value))
    return value.value
def poll():
    while not commands.empty():
        command = commands.get()
        if command == "stop":
            px.px_stop(context)
            while state() != 0:
                root.update()
        else:
            options = json.dumps({"schemaVersion": 1, "mode": command, "effectId": "bicubic"})
            print("started", px.px_start(context, hwnd, options.encode()), flush=True)
        print("done", command, flush=True)
    root.after(20, poll)
root.after(20, poll)
root.mainloop()
"#;

struct TkGame {
    window: std::mem::ManuallyDrop<TestWindow>,
    child: std::process::Child,
    done: mpsc::Receiver<String>,
}

impl TkGame {
    fn open() -> Self {
        use std::io::BufRead;
        let script = std::env::temp_dir().join("xenon_magpie_live_game.py");
        std::fs::write(&script, TK_GAME).unwrap();
        let pixelift = std::env::var("XENON_PIXELIFT").expect("XENON_PIXELIFT names pixelift.dll");
        let mut child = std::process::Command::new("py")
            .arg("-I")
            .arg(&script)
            .arg(pixelift)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("Python runs the test game");
        let (tx, rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let line = line.unwrap();
                let mut parts = line.split_whitespace();
                match parts.next() {
                    Some("done") => done_tx.send(parts.next().unwrap().to_string()).unwrap(),
                    Some("started") => assert_eq!(parts.next(), Some("0"), "pixelift started"),
                    Some("hwnd") => tx
                        .send(parts.next().unwrap().parse::<isize>().unwrap())
                        .unwrap(),
                    Some("click") => {
                        let x = parts.next().unwrap().parse().unwrap();
                        let y = parts.next().unwrap().parse().unwrap();
                        CLICKS.lock().unwrap().push((x, y));
                    }
                    _ => {}
                }
            }
        });
        let raw = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        Self {
            window: std::mem::ManuallyDrop::new(TestWindow(raw)),
            child,
            done,
        }
    }

    fn magpie(&mut self, command: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{command}").unwrap();
        stdin.flush().unwrap();
        assert_eq!(
            self.done.recv_timeout(Duration::from_secs(10)).unwrap(),
            command
        );
    }
}

impl Drop for TkGame {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

impl TestWindow {
    fn open() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                lpszClassName: w!("XenonMagpieLive"),
                hbrBackground: HBRUSH(CreateSolidBrush(COLORREF(0x0000_80ff)).0),
                ..Default::default()
            };
            RegisterClassW(&class);
            let mut frame = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: WIDTH,
                bottom: HEIGHT,
            };
            AdjustWindowRect(&mut frame, WS_OVERLAPPEDWINDOW, false).unwrap();
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("XenonMagpieLive"),
                w!("Xenon Magpie live test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                frame.right - frame.left,
                frame.bottom - frame.top,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let _ = SetForegroundWindow(window);
            tx.send(window.0 as isize).unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        });
        Self(rx.recv().unwrap())
    }

    fn hwnd(&self) -> HWND {
        HWND(self.0 as *mut c_void)
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

struct Phone {
    session: Session,
    size: (u16, u16),
}

impl Phone {
    fn connect(engine: &mut Engine) -> Self {
        let address = SocketAddr::from((
            [127, 0, 0, 1],
            engine.info()["port"].as_u64().unwrap() as u16,
        ));
        let pin = engine.start_pairing(None);
        let identity = Identity::generate("magpie phone").unwrap();
        let mut session = Session::connect(
            ConnectOptions {
                address,
                identity: &identity,
                pinned_engine: None,
                device_name: "Magpie live test".into(),
                screen: (2400, 1080),
                timeout: Duration::from_secs(10),
                version: protocol::PROTOCOL_VERSION,
                features: u32::MAX,
            },
            move |_| Some(pin),
        )
        .unwrap();
        session.set_timeout(Duration::from_millis(200)).unwrap();
        Self {
            session,
            size: (0, 0),
        }
    }

    fn keyframe(&mut self, within: Duration) -> Option<Vec<u8>> {
        let deadline = Instant::now() + within;
        self.session.send(&ClientMessage::RequestKeyframe).unwrap();
        while Instant::now() < deadline {
            match self.session.receive() {
                Ok(ServerMessage::VideoFormat { width, height, .. }) => self.size = (width, height),
                Ok(ServerMessage::VideoFrame { flags, data, .. })
                    if flags & protocol::VIDEO_FLAG_KEYFRAME != 0 =>
                {
                    return Some(data);
                }
                _ => {}
            }
        }
        None
    }

    fn drain(&mut self) {
        let quiet = Duration::from_millis(400);
        let mut last = Instant::now();
        while last.elapsed() < quiet {
            if self.session.receive().is_ok() {
                last = Instant::now();
            }
        }
    }

    fn wait_for_size(&mut self, size: (u16, u16), within: Duration) {
        let deadline = Instant::now() + within;
        while self.size != size {
            assert!(
                Instant::now() < deadline,
                "expected {size:?}, got {:?}",
                self.size
            );
            self.keyframe(Duration::from_millis(500));
        }
    }

    fn pointer(&mut self, action: PointerAction, x: f32, y: f32) {
        self.session
            .send(&ClientMessage::Pointer {
                action,
                button: MouseButton::Left,
                x,
                y,
            })
            .unwrap();
    }

    fn tap(&mut self, x: f32, y: f32) -> (i32, i32) {
        CLICKS.lock().unwrap().clear();
        self.pointer(PointerAction::Move, x, y);
        self.pointer(PointerAction::Down, x, y);
        self.pointer(PointerAction::Up, x, y);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let _ = self.session.receive();
            if let Some(click) = CLICKS.lock().unwrap().first() {
                return *click;
            }
            assert!(Instant::now() < deadline, "the tap never clicked");
        }
    }
}

fn near(click: (i32, i32), x: f32, y: f32) -> bool {
    let expected = (
        (x * (WIDTH - 1) as f32).round() as i32,
        (y * (HEIGHT - 1) as f32).round() as i32,
    );
    (click.0 - expected.0).abs() <= 3 && (click.1 - expected.1).abs() <= 3
}

fn click_to_front(window: &TestWindow) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
        SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let mut client = windows::Win32::Foundation::POINT { x: 10, y: 10 };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window.hwnd(), &mut client);
        SetCursorPos(client.x, client.y).unwrap();
        let click = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        SendInput(
            &[click(MOUSEEVENTF_LEFTDOWN), click(MOUSEEVENTF_LEFTUP)],
            size_of::<INPUT>() as i32,
        );
        std::thread::sleep(Duration::from_millis(200));
        println!(
            "foreground is the test window: {}",
            GetForegroundWindow() == window.hwnd()
        );
    }
}

fn out_dir() -> PathBuf {
    let out = std::env::var("XENON_LIVE_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("xenon-live"));
    std::fs::create_dir_all(&out).unwrap();
    out
}

fn engine_for(window: &TestWindow, follow_magpie: bool) -> Engine {
    let mut engine = Engine::new(EngineOptions::default()).unwrap();
    engine
        .listen(Some(
            r#"{"bind":"127.0.0.1","port":0,"discovery":false,"audio":false}"#,
        ))
        .unwrap();
    engine
        .attach(
            Target::Hwnd(window.0),
            Some(&format!(r#"{{"followMagpie":{follow_magpie}}}"#)),
        )
        .unwrap();
    engine
}

fn assert_taps(phone: &mut Phone, label: &str) {
    for (x, y) in [(0.25, 0.25), (0.75, 0.6), (0.1, 0.9)] {
        unsafe { SetCursorPos(3, 3).unwrap() };
        std::thread::sleep(Duration::from_millis(100));
        let click = phone.tap(x, y);
        println!("{label}: tap ({x}, {y}) clicked {click:?}");
        assert!(
            near(click, x, y),
            "{label}: tap ({x}, {y}) clicked {click:?}"
        );
    }
    let first = phone.tap(0.4, 0.4);
    let second = phone.tap(0.6, 0.5);
    assert!(
        near(first, 0.4, 0.4) && near(second, 0.6, 0.5),
        "{label}: repeated taps"
    );
}

#[test]
#[ignore = "opens a window and streams it with the real GPU pipeline"]
fn static_window_keyframe_arrives_live() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).ok() };
    let window = TestWindow::open();
    let mut engine = engine_for(&window, false);
    let mut phone = Phone::connect(&mut engine);
    assert!(
        phone.keyframe(Duration::from_secs(3)).is_some(),
        "first keyframe"
    );
    std::thread::sleep(Duration::from_millis(1500));
    for round in 0..3 {
        phone.drain();
        let asked = Instant::now();
        assert!(
            phone.keyframe(Duration::from_secs(1)).is_some(),
            "round {round}: a static window still delivers a keyframe within a second"
        );
        println!(
            "round {round}: keyframe after {:?}, encoder {}",
            asked.elapsed(),
            engine.info()["encoder"]
        );
        std::thread::sleep(Duration::from_millis(700));
    }
}

#[test]
#[ignore = "scales a window with pixelift (XENON_PIXELIFT) and covers the screen"]
fn streams_and_taps_through_magpie_live() {
    let _ = log::set_logger(&Print).map(|()| log::set_max_level(log::LevelFilter::Info));
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).ok() };
    let out = out_dir();
    let mut game = TkGame::open();
    let window = TestWindow(game.window.0);
    let window = std::mem::ManuallyDrop::new(window);
    click_to_front(&window);
    CLICKS.lock().unwrap().clear();
    let mut engine = engine_for(&window, true);
    let mut phone = Phone::connect(&mut engine);
    phone
        .session
        .send(&ClientMessage::StreamSettings(StreamSettings {
            max_width: 1920,
            max_height: 1080,
            fps: 60,
            bitrate_kbps: 12_000,
            adaptive: false,
        }))
        .unwrap();
    phone.wait_for_size((WIDTH as u16, HEIGHT as u16), Duration::from_secs(3));
    assert_taps(&mut phone, "no Magpie");

    game.magpie("fullscreen");
    phone.wait_for_size((1440, 1080), Duration::from_secs(4));
    let keyframe = phone.keyframe(Duration::from_secs(2)).unwrap();
    std::fs::File::create(out.join("magpie-fullscreen.h264"))
        .unwrap()
        .write_all(&keyframe)
        .unwrap();
    assert_taps(&mut phone, "fullscreen Magpie");

    CLICKS.lock().unwrap().clear();
    phone.pointer(PointerAction::Move, 0.2, 0.5);
    phone.pointer(PointerAction::Down, 0.2, 0.5);
    for step in 1..=6 {
        phone.pointer(PointerAction::Move, 0.2 + step as f32 * 0.1, 0.5);
        std::thread::sleep(Duration::from_millis(30));
    }
    phone.pointer(PointerAction::Up, 0.8, 0.5);
    std::thread::sleep(Duration::from_millis(300));
    let press = CLICKS
        .lock()
        .unwrap()
        .first()
        .copied()
        .expect("drag pressed");
    assert!(
        near(press, 0.2, 0.5),
        "drag starts where touched: {press:?}"
    );

    game.magpie("stop");
    phone.wait_for_size((WIDTH as u16, HEIGHT as u16), Duration::from_secs(4));
    assert_taps(&mut phone, "after Magpie stopped");

    game.magpie("windowed");
    let deadline = Instant::now() + Duration::from_secs(4);
    while phone.size == (WIDTH as u16, HEIGHT as u16) && Instant::now() < deadline {
        phone.keyframe(Duration::from_millis(500));
    }
    let keyframe = phone.keyframe(Duration::from_secs(2)).unwrap();
    println!("windowed Magpie streams {:?}", phone.size);
    std::fs::File::create(out.join("magpie-windowed.h264"))
        .unwrap()
        .write_all(&keyframe)
        .unwrap();
    assert_ne!(
        phone.size,
        (WIDTH as u16, HEIGHT as u16),
        "windowed picture is upscaled"
    );
    assert_taps(&mut phone, "windowed Magpie");
    println!(
        "connection still up: {}",
        engine.info()["client"].is_object()
    );
    assert!(engine.info()["client"].is_object());
}
