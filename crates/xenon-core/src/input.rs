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
}

pub type InputFactory = Box<dyn Fn() -> Box<dyn InputSink> + Send + Sync>;

pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21;
    pub const DOWN: u16 = 0x28;
    pub const DELETE: u16 = 0x2E;
    pub const DIGIT_0: u16 = 0x30;
    pub const DIGIT_9: u16 = 0x39;
    pub const KEY_A: u16 = 0x41;
    pub const KEY_Z: u16 = 0x5A;
    pub const F1: u16 = 0x70;
    pub const F12: u16 = 0x7B;
    pub const LSHIFT: u16 = 0xA0;
    pub const RCONTROL: u16 = 0xA3;
}

// Windows, Alt and menu keys stay blocked so a client can't leave the target app.
pub fn is_allowed_key(key: u16) -> bool {
    use vk::*;
    matches!(
        key,
        BACK | TAB
            | RETURN
            | SHIFT
            | CONTROL
            | ESCAPE
            | SPACE
            | PRIOR..=DOWN
            | DELETE
            | DIGIT_0..=DIGIT_9
            | KEY_A..=KEY_Z
            | F1..=F12
            | LSHIFT..=RCONTROL
    )
}

pub fn from_message(message: &ClientMessage, allow_keyboard: bool) -> Option<InputEvent> {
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
        ClientMessage::Key { vk, down } if allow_keyboard && is_allowed_key(vk) => {
            Some(InputEvent::Key { vk, down })
        }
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
    fn key_whitelist() {
        assert!(is_allowed_key(0x0D));
        assert!(is_allowed_key(0x11));
        assert!(is_allowed_key(0x41));
        assert!(!is_allowed_key(0x5B)); // left Windows
        assert!(!is_allowed_key(0x12)); // Alt
        assert!(!is_allowed_key(0x2C)); // Print Screen
        let blocked = ClientMessage::Key {
            vk: 0x5B,
            down: true,
        };
        assert_eq!(from_message(&blocked, true), None);
        let enter = ClientMessage::Key {
            vk: 0x0D,
            down: true,
        };
        assert_eq!(from_message(&enter, false), None);
        assert!(from_message(&enter, true).is_some());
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
