use crate::protocol::{ClientMessage, MouseButton, PointerAction};
use std::collections::HashSet;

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

/// A session's input, following the slot: held keys are released when the target changes.
pub struct SessionInput {
    slot: std::sync::Arc<InputSlot>,
    generation: Option<u64>,
    input: Option<TrackedInput>,
}

impl SessionInput {
    pub fn new(slot: std::sync::Arc<InputSlot>) -> Self {
        Self {
            slot,
            generation: None,
            input: None,
        }
    }

    pub fn current(&mut self) -> Option<&mut TrackedInput> {
        let generation = self.slot.generation();
        if self.generation != Some(generation) {
            self.release();
            self.generation = Some(generation);
            self.input = self.slot.open().map(TrackedInput::new);
        }
        self.input.as_mut()
    }

    pub fn release(&mut self) {
        if let Some(mut input) = self.input.take() {
            input.release_all();
        }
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

pub struct TrackedInput {
    sink: Box<dyn InputSink>,
    keys: HashSet<u16>,
    buttons: HashSet<MouseButton>,
    last_position: (f32, f32),
}

impl TrackedInput {
    pub fn new(sink: Box<dyn InputSink>) -> Self {
        Self {
            sink,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            last_position: (0.5, 0.5),
        }
    }

    pub fn inject(&mut self, event: InputEvent) {
        match event {
            InputEvent::Key { vk, down: true } => {
                self.keys.insert(vk);
            }
            InputEvent::Key { vk, down: false } => {
                if !self.keys.remove(&vk) {
                    return;
                }
            }
            InputEvent::MouseButton { button, down, x, y } => {
                self.last_position = (x, y);
                if down {
                    self.buttons.insert(button);
                } else if !self.buttons.remove(&button) {
                    return;
                }
            }
            InputEvent::MouseMove { x, y } | InputEvent::Scroll { x, y, .. } => {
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
            if !self.keys.contains(&vk) && !pressed.contains(&vk) {
                pressed.push(vk);
            }
        }
        for &vk in &pressed {
            self.sink.inject(InputEvent::Key { vk, down: true });
        }
        for &vk in pressed.iter().rev() {
            self.sink.inject(InputEvent::Key { vk, down: false });
        }
    }

    pub fn release_all(&mut self) {
        let (x, y) = self.last_position;
        let mut buttons: Vec<_> = self.buttons.drain().collect();
        buttons.sort_by_key(|button| *button as u8);
        for button in buttons {
            self.sink.inject(InputEvent::MouseButton {
                button,
                down: false,
                x,
                y,
            });
        }
        let mut keys: Vec<_> = self.keys.drain().collect();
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
            events[2..],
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
        assert_eq!(events.len(), 4);
    }
}
