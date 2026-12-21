use crate::protocol::{ClientMessage, MouseButton, PointerAction};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
        x: f32,
        y: f32,
    },
    Scroll {
        dx: i16,
        dy: i16,
        x: f32,
        y: f32,
    },
    Key {
        vk: u16,
        down: bool,
    },
}

pub trait InputSink: Send {
    fn inject(&mut self, event: InputEvent);

    /// Types characters without key codes, so they can't form shortcuts with held keys.
    fn text(&mut self, _text: &str) {}
}

pub const MAX_TEXT_CHARS: usize = 256;

/// The text a phone may type: no control characters, at most 256 characters, and only when
/// keyboard input is allowed.
pub fn typeable_text(text: &str, keys: KeyPolicy) -> Option<String> {
    if !keys.keyboard {
        return None;
    }
    let text: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT_CHARS)
        .collect();
    (!text.is_empty()).then_some(text)
}

pub type InputFactory = Box<dyn Fn() -> Box<dyn InputSink> + Send + Sync>;

/// Where phone input goes: `attach` sets the target and `detach` clears it.
#[derive(Default)]
pub struct InputSlot {
    generation: std::sync::atomic::AtomicU64,
    factory: std::sync::Mutex<Option<InputFactory>>,
}

impl InputSlot {
    pub fn set(&self, factory: Option<InputFactory>) {
        *self.factory.lock().unwrap() = factory;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    fn open(&self) -> Option<Box<dyn InputSink>> {
        self.factory
            .lock()
            .unwrap()
            .as_ref()
            .map(|factory| factory())
    }
}

enum Command {
    Inject(InputEvent),
    Text(String),
    Combo(Vec<u16>),
}

const TARGET_POLL: Duration = Duration::from_millis(100);

/// A session's input, following the slot: held keys are released when the target changes.
pub struct SessionInput {
    commands: Option<std::sync::mpsc::Sender<Command>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

struct Worker {
    slot: Arc<InputSlot>,
    generation: Option<u64>,
    input: Option<TrackedInput>,
}

impl Worker {
    fn current(&mut self) -> Option<&mut TrackedInput> {
        let generation = self.slot.generation();
        if self.generation != Some(generation) {
            self.release();
            self.generation = Some(generation);
            self.input = self.slot.open().map(TrackedInput::new);
        }
        self.input.as_mut()
    }

    fn release(&mut self) {
        if let Some(mut input) = self.input.take() {
            input.release_all();
        }
    }

    fn run(mut self, commands: std::sync::mpsc::Receiver<Command>) {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            let command = match commands.recv_timeout(TARGET_POLL) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let Some(input) = self.current() else {
                continue;
            };
            match command {
                Some(Command::Inject(event)) => input.inject(event),
                Some(Command::Text(text)) => input.text(&text),
                Some(Command::Combo(keys)) => input.combo(&keys),
                None => {}
            }
        }
        self.release();
    }
}

impl SessionInput {
    pub fn new(slot: Arc<InputSlot>) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = Worker {
            slot,
            generation: None,
            input: None,
        };
        let worker = std::thread::Builder::new()
            .name("xenon-input".into())
            .spawn(move || worker.run(receiver))
            .map_err(|error| log::error!("input thread did not start: {error}"))
            .ok();
        Self {
            commands: worker.is_some().then_some(sender),
            worker,
        }
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    pub fn inject(&self, event: InputEvent) {
        self.send(Command::Inject(event));
    }

    pub fn text(&self, text: String) {
        self.send(Command::Text(text));
    }

    pub fn combo(&self, keys: Vec<u16>) {
        self.send(Command::Combo(keys));
    }

    pub fn release(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for SessionInput {
    fn drop(&mut self) {
        self.release();
    }
}

pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12;
    pub const PAUSE: u16 = 0x13;
    pub const CAPITAL: u16 = 0x14;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21;
    pub const DOWN: u16 = 0x28;
    pub const SNAPSHOT: u16 = 0x2C;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
    pub const DIGIT_0: u16 = 0x30;
    pub const DIGIT_9: u16 = 0x39;
    pub const KEY_A: u16 = 0x41;
    pub const KEY_Z: u16 = 0x5A;
    pub const LWIN: u16 = 0x5B;
    pub const APPS: u16 = 0x5D;
    pub const NUMPAD0: u16 = 0x60;
    pub const DIVIDE: u16 = 0x6F;
    pub const F1: u16 = 0x70;
    pub const F24: u16 = 0x87;
    pub const NUMLOCK: u16 = 0x90;
    pub const SCROLL: u16 = 0x91;
    pub const LSHIFT: u16 = 0xA0;
    pub const RCONTROL: u16 = 0xA3;
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5;
    pub const OEM_1: u16 = 0xBA;
    pub const OEM_3: u16 = 0xC0;
    pub const OEM_4: u16 = 0xDB;
    pub const OEM_8: u16 = 0xDF;
    pub const OEM_102: u16 = 0xE2;
}

pub fn is_standard_key(key: u16) -> bool {
    use vk::*;
    matches!(
        key,
        BACK | TAB
            | RETURN
            | SHIFT
            | CONTROL
            | PAUSE
            | CAPITAL
            | ESCAPE
            | SPACE
            | PRIOR..=DOWN
            | INSERT
            | DELETE
            | DIGIT_0..=DIGIT_9
            | KEY_A..=KEY_Z
            | NUMPAD0..=DIVIDE
            | F1..=F24
            | NUMLOCK
            | SCROLL
            | LSHIFT..=RCONTROL
            | OEM_1..=OEM_3
            | OEM_4..=OEM_8
            | OEM_102
    )
}

pub fn is_system_key(key: u16) -> bool {
    use vk::*;
    matches!(key, MENU | LMENU | RMENU | LWIN..=APPS | SNAPSHOT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPolicy {
    pub keyboard: bool,
    pub system_keys: bool,
}

impl KeyPolicy {
    pub fn allows(self, key: u16) -> bool {
        self.keyboard && (is_standard_key(key) || (self.system_keys && is_system_key(key)))
    }
}

pub fn from_message(message: &ClientMessage, keys: KeyPolicy) -> Option<InputEvent> {
    match *message {
        ClientMessage::Pointer {
            action: PointerAction::Move,
            x,
            y,
            ..
        } => Some(InputEvent::MouseMove { x, y }),
        ClientMessage::Pointer {
            action,
            button,
            x,
            y,
        } => Some(InputEvent::MouseButton {
            button,
            down: action == PointerAction::Down,
            x,
            y,
        }),
        ClientMessage::Scroll { dx, dy, x, y } => Some(InputEvent::Scroll { dx, dy, x, y }),
        ClientMessage::Key { vk, down } if keys.allows(vk) => Some(InputEvent::Key { vk, down }),
        _ => None,
    }
}

pub const CLICK_SETTLE: Duration = Duration::from_millis(16);
pub const CLICK_HOLD: Duration = Duration::from_millis(50);
pub const KEY_HOLD: Duration = Duration::from_millis(50);

pub trait Clock: Send {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub struct TrackedInput {
    sink: Box<dyn InputSink>,
    clock: Box<dyn Clock>,
    keys: HashMap<u16, Instant>,
    buttons: HashMap<MouseButton, Instant>,
    last_position: (f32, f32),
    last_move: Option<((f32, f32), Instant)>,
}

impl TrackedInput {
    pub fn new(sink: Box<dyn InputSink>) -> Self {
        Self::with_clock(sink, Box::new(SystemClock))
    }

    pub fn with_clock(sink: Box<dyn InputSink>, clock: Box<dyn Clock>) -> Self {
        Self {
            sink,
            clock,
            keys: HashMap::new(),
            buttons: HashMap::new(),
            last_position: (0.5, 0.5),
            last_move: None,
        }
    }

    fn wait_until(&mut self, due: Instant) {
        let now = self.clock.now();
        if due > now {
            self.clock.sleep(due - now);
        }
    }

    fn move_to(&mut self, x: f32, y: f32) {
        self.last_move = Some(((x, y), self.clock.now()));
        self.sink.inject(InputEvent::MouseMove { x, y });
    }

    pub fn inject(&mut self, event: InputEvent) {
        match event {
            InputEvent::Key { vk, down: true } => {
                let now = self.clock.now();
                self.keys.entry(vk).or_insert(now);
            }
            InputEvent::Key { vk, down: false } => {
                let Some(pressed_at) = self.keys.remove(&vk) else {
                    return;
                };
                self.wait_until(pressed_at + KEY_HOLD);
            }
            InputEvent::MouseButton {
                button,
                down: true,
                x,
                y,
            } => {
                self.last_position = (x, y);
                let moved_at = match self.last_move {
                    Some((position, at)) if position == (x, y) => at,
                    _ => {
                        self.move_to(x, y);
                        self.clock.now()
                    }
                };
                self.wait_until(moved_at + CLICK_SETTLE);
                self.buttons.insert(button, self.clock.now());
            }
            InputEvent::MouseButton {
                button,
                down: false,
                x,
                y,
            } => {
                self.last_position = (x, y);
                let Some(pressed_at) = self.buttons.remove(&button) else {
                    return;
                };
                self.wait_until(pressed_at + CLICK_HOLD);
            }
            InputEvent::MouseMove { x, y } => {
                self.last_position = (x, y);
                self.move_to(x, y);
                return;
            }
            InputEvent::Scroll { x, y, .. } => {
                self.last_position = (x, y);
            }
        }
        self.sink.inject(event);
    }

    pub fn text(&mut self, text: &str) {
        self.sink.text(text);
    }

    pub fn combo(&mut self, keys: &[u16]) {
        let mut pressed: Vec<u16> = Vec::with_capacity(keys.len());
        for &vk in keys {
            if !self.keys.contains_key(&vk) && !pressed.contains(&vk) {
                pressed.push(vk);
            }
        }
        for &vk in &pressed {
            self.sink.inject(InputEvent::Key { vk, down: true });
        }
        if !pressed.is_empty() {
            let held_from = self.clock.now();
            self.wait_until(held_from + KEY_HOLD);
        }
        for &vk in pressed.iter().rev() {
            self.sink.inject(InputEvent::Key { vk, down: false });
        }
    }

    pub fn release_all(&mut self) {
        let (x, y) = self.last_position;
        let mut buttons: Vec<_> = self.buttons.drain().map(|(button, _)| button).collect();
        buttons.sort_by_key(|button| *button as u8);
        for button in buttons {
            self.sink.inject(InputEvent::MouseButton {
                button,
                down: false,
                x,
                y,
            });
        }
        let mut keys: Vec<_> = self.keys.drain().map(|(vk, _)| vk).collect();
        keys.sort_unstable();
        for vk in keys {
            self.sink.inject(InputEvent::Key { vk, down: false });
        }
    }
}

impl Drop for TrackedInput {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<InputEvent>>>);

    impl InputSink for Recorder {
        fn inject(&mut self, event: InputEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[test]
    fn typeable_text_drops_controls_and_caps_length() {
        let keys = KeyPolicy {
            keyboard: true,
            system_keys: false,
        };
        assert_eq!(
            typeable_text("ユ\tキ\u{1b}!\u{7f}", keys).as_deref(),
            Some("ユキ!")
        );
        assert_eq!(typeable_text("\n\r", keys), None);
        let long = "あ".repeat(MAX_TEXT_CHARS + 10);
        assert_eq!(
            typeable_text(&long, keys).unwrap().chars().count(),
            MAX_TEXT_CHARS
        );
        let no_keyboard = KeyPolicy {
            keyboard: false,
            system_keys: false,
        };
        assert_eq!(typeable_text("abc", no_keyboard), None);
    }

    #[test]
    fn key_policy() {
        let standard = KeyPolicy {
            keyboard: true,
            system_keys: false,
        };
        let system = KeyPolicy {
            system_keys: true,
            ..standard
        };
        let off = KeyPolicy {
            keyboard: false,
            system_keys: true,
        };
        for key in [
            vk::RETURN,
            vk::CONTROL,
            vk::KEY_A,
            vk::NUMPAD0,
            vk::OEM_1,
            vk::F24,
        ] {
            assert!(standard.allows(key) && system.allows(key) && !off.allows(key));
        }
        for key in [vk::MENU, vk::LWIN, vk::APPS, vk::RMENU, vk::SNAPSHOT] {
            assert!(!standard.allows(key) && system.allows(key) && !off.allows(key));
        }
        assert!(!system.allows(0x5F));
        assert!(!system.allows(0xAD));

        let win = ClientMessage::Key {
            vk: vk::LWIN,
            down: true,
        };
        assert_eq!(from_message(&win, standard), None);
        assert!(from_message(&win, system).is_some());
    }

    #[test]
    fn combo_presses_in_order_and_releases_in_reverse() {
        let recorder = Recorder::default();
        let mut input = TrackedInput::new(Box::new(recorder.clone()));
        input.inject(InputEvent::Key {
            vk: vk::CONTROL,
            down: true,
        });
        input.combo(&[vk::CONTROL, vk::SHIFT, vk::ESCAPE, vk::SHIFT]);
        let key = |vk, down| InputEvent::Key { vk, down };
        assert_eq!(
            recorder.0.lock().unwrap()[1..],
            [
                key(vk::SHIFT, true),
                key(vk::ESCAPE, true),
                key(vk::ESCAPE, false),
                key(vk::SHIFT, false),
            ]
        );
        drop(input);
        assert_eq!(
            recorder.0.lock().unwrap().last(),
            Some(&key(vk::CONTROL, false))
        );
    }

    #[test]
    fn releases_held_input_on_drop() {
        let recorder = Recorder::default();
        {
            let mut input = TrackedInput::new(Box::new(recorder.clone()));
            input.inject(InputEvent::Key {
                vk: 0x11,
                down: true,
            });
            input.inject(InputEvent::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 0.3,
                y: 0.4,
            });
            // An unmatched release is swallowed.
            input.inject(InputEvent::Key {
                vk: 0x20,
                down: false,
            });
        }
        let events = recorder.0.lock().unwrap().clone();
        assert_eq!(
            events[1],
            InputEvent::MouseMove { x: 0.3, y: 0.4 },
            "the cursor moves before the press"
        );
        assert_eq!(
            events[3..],
            [
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 0.3,
                    y: 0.4
                },
                InputEvent::Key {
                    vk: 0x11,
                    down: false
                },
            ]
        );
        assert_eq!(events.len(), 5);
    }

    #[derive(Clone)]
    struct FakeClock(Arc<Mutex<Instant>>);

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *self.0.lock().unwrap()
        }

        fn sleep(&mut self, duration: Duration) {
            *self.0.lock().unwrap() += duration;
        }
    }

    #[derive(Clone)]
    struct TimedRecorder(Arc<Mutex<Vec<(InputEvent, Instant)>>>, FakeClock);

    impl InputSink for TimedRecorder {
        fn inject(&mut self, event: InputEvent) {
            let now = self.1.now();
            self.0.lock().unwrap().push((event, now));
        }
    }

    fn paced() -> (TrackedInput, TimedRecorder, Instant) {
        let start = Instant::now();
        let clock = FakeClock(Arc::new(Mutex::new(start)));
        let recorder = TimedRecorder(Arc::default(), clock.clone());
        let input = TrackedInput::with_clock(Box::new(recorder.clone()), Box::new(clock));
        (input, recorder, start)
    }

    fn button(down: bool, x: f32, y: f32) -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            down,
            x,
            y,
        }
    }

    #[test]
    fn tap_moves_first_and_holds_the_button() {
        let (mut input, recorder, start) = paced();
        input.inject(button(true, 0.2, 0.7));
        input.inject(button(false, 0.2, 0.7));
        let events = recorder.0.lock().unwrap().clone();
        assert_eq!(
            events.iter().map(|(event, _)| *event).collect::<Vec<_>>(),
            [
                InputEvent::MouseMove { x: 0.2, y: 0.7 },
                button(true, 0.2, 0.7),
                button(false, 0.2, 0.7),
            ]
        );
        assert_eq!(events[0].1, start);
        assert_eq!(events[1].1 - events[0].1, CLICK_SETTLE);
        assert_eq!(events[2].1 - events[1].1, CLICK_HOLD);
    }

    #[test]
    fn key_taps_and_combos_are_held() {
        let (mut input, recorder, start) = paced();
        let key = |vk, down| InputEvent::Key { vk, down };
        input.inject(key(vk::ESCAPE, true));
        input.inject(key(vk::ESCAPE, false));
        input.combo(&[vk::CONTROL, 0x53]);
        let events = recorder.0.lock().unwrap().clone();
        assert_eq!(
            events.iter().map(|(event, _)| *event).collect::<Vec<_>>(),
            [
                key(vk::ESCAPE, true),
                key(vk::ESCAPE, false),
                key(vk::CONTROL, true),
                key(0x53, true),
                key(0x53, false),
                key(vk::CONTROL, false),
            ]
        );
        assert_eq!(events[0].1, start);
        assert_eq!(events[1].1 - events[0].1, KEY_HOLD);
        assert_eq!(events[4].1 - events[3].1, KEY_HOLD);
    }

    #[test]
    fn quick_taps_stay_in_order_and_each_is_held() {
        let (mut input, recorder, _) = paced();
        for (x, y) in [(0.1, 0.1), (0.9, 0.9)] {
            input.inject(button(true, x, y));
            input.inject(button(false, x, y));
        }
        let events = recorder.0.lock().unwrap().clone();
        let kinds: Vec<_> = events.iter().map(|(event, _)| *event).collect();
        assert_eq!(
            kinds,
            [
                InputEvent::MouseMove { x: 0.1, y: 0.1 },
                button(true, 0.1, 0.1),
                button(false, 0.1, 0.1),
                InputEvent::MouseMove { x: 0.9, y: 0.9 },
                button(true, 0.9, 0.9),
                button(false, 0.9, 0.9),
            ]
        );
        for pair in [(1, 2), (4, 5)] {
            assert!(events[pair.1].1 - events[pair.0].1 >= CLICK_HOLD);
        }
        assert!(events[4].1 - events[3].1 >= CLICK_SETTLE);
    }

    #[test]
    fn drag_reuses_the_phone_move_and_does_not_wait_when_held_long() {
        let (mut input, recorder, _) = paced();
        input.inject(InputEvent::MouseMove { x: 0.3, y: 0.3 });
        input.inject(button(true, 0.3, 0.3));
        for step in 1..=5 {
            input.inject(InputEvent::MouseMove {
                x: 0.3 + step as f32 * 0.1,
                y: 0.3,
            });
            input.clock.sleep(Duration::from_millis(20));
        }
        input.inject(button(false, 0.8, 0.3));
        let events = recorder.0.lock().unwrap().clone();
        assert_eq!(events.len(), 8, "no extra move before the press");
        assert_eq!(events[1].1 - events[0].1, CLICK_SETTLE);
        assert_eq!(
            events[7].1,
            events[6].1 + Duration::from_millis(20),
            "a long drag releases without waiting"
        );
    }

    #[test]
    fn session_input_keeps_order_off_thread_and_releases_on_target_change() {
        let recorder = Recorder::default();
        let slot = Arc::new(InputSlot::default());
        let factory =
            |recorder: Recorder| -> InputFactory { Box::new(move || Box::new(recorder.clone())) };
        slot.set(Some(factory(recorder.clone())));
        let mut input = SessionInput::new(slot.clone());

        let queued = Instant::now();
        input.inject(button(true, 0.5, 0.5));
        input.inject(button(false, 0.5, 0.5));
        input.inject(InputEvent::Key {
            vk: vk::CONTROL,
            down: true,
        });
        assert!(
            queued.elapsed() < CLICK_SETTLE,
            "the caller never waits on click timing"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while recorder.0.lock().unwrap().len() < 4 {
            assert!(Instant::now() < deadline, "input arrives");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            recorder.0.lock().unwrap()[..],
            [
                InputEvent::MouseMove { x: 0.5, y: 0.5 },
                button(true, 0.5, 0.5),
                button(false, 0.5, 0.5),
                InputEvent::Key {
                    vk: vk::CONTROL,
                    down: true
                },
            ]
        );

        slot.set(Some(factory(Recorder::default())));
        let deadline = Instant::now() + Duration::from_secs(2);
        while recorder.0.lock().unwrap().len() < 5 {
            assert!(Instant::now() < deadline, "held Ctrl is released");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            recorder.0.lock().unwrap()[4],
            InputEvent::Key {
                vk: vk::CONTROL,
                down: false
            }
        );
        input.release();
    }
}
