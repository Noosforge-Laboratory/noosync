//! Platform-neutral input events.
//!
//! Keys travel as USB HID usage codes (keyboard/keypad page 0x07) so neither
//! side needs to know the other's native key codes. Buttons use the Linux
//! evdev `BTN_*` numbers, which are a convenient, stable namespace.

use serde::{Deserialize, Serialize};

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;

/// HID usage of the Escape key.
pub const HID_ESCAPE: u32 = 0x29;
pub const HID_LEFT_CTRL: u32 = 0xE0;
pub const HID_LEFT_SHIFT: u32 = 0xE1;
pub const HID_LEFT_ALT: u32 = 0xE2;
pub const HID_RIGHT_CTRL: u32 = 0xE4;
pub const HID_RIGHT_SHIFT: u32 = 0xE5;
pub const HID_RIGHT_ALT: u32 = 0xE6;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Pointer movement. `dx`/`dy` are the raw relative deltas; `x`/`y` is
    /// the controller's virtual cursor in the *controlled* desktop's
    /// coordinates. Backends that can position absolutely use `x`/`y` (no
    /// pointer-acceleration drift); others use the deltas.
    Motion {
        dx: f32,
        dy: f32,
        x: f32,
        y: f32,
    },
    Button {
        code: u32,
        pressed: bool,
    },
    /// Scroll. `discrete` counts wheel clicks (120ths are not used);
    /// `dx`/`dy` are smooth-scroll amounts in pixels when available.
    Scroll {
        dx: f32,
        dy: f32,
        discrete_x: i32,
        discrete_y: i32,
    },
    /// A key, as a HID usage code.
    Key {
        usage: u32,
        pressed: bool,
    },
}

/// Tracks pressed keys and buttons on the controlled side so that every
/// press can be released when a session ends for any reason (leave,
/// disconnect, keepalive timeout, revoke). Prevents stuck keys.
#[derive(Debug, Default)]
pub struct PressedTracker {
    keys: Vec<u32>,
    buttons: Vec<u32>,
}

impl PressedTracker {
    pub fn observe(&mut self, ev: &InputEvent) {
        match *ev {
            InputEvent::Key { usage, pressed } => toggle(&mut self.keys, usage, pressed),
            InputEvent::Button { code, pressed } => toggle(&mut self.buttons, code, pressed),
            _ => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    /// Release events for everything still held, most recent first, and
    /// forget them.
    pub fn drain_releases(&mut self) -> Vec<InputEvent> {
        let mut out = Vec::with_capacity(self.keys.len() + self.buttons.len());
        out.extend(self.buttons.drain(..).rev().map(|code| InputEvent::Button {
            code,
            pressed: false,
        }));
        out.extend(self.keys.drain(..).rev().map(|usage| InputEvent::Key {
            usage,
            pressed: false,
        }));
        out
    }
}

fn toggle(set: &mut Vec<u32>, code: u32, pressed: bool) {
    if pressed {
        if !set.contains(&code) {
            set.push(code);
        }
    } else {
        set.retain(|c| *c != code);
    }
}

/// Detects the emergency release chord Ctrl+Alt+Shift+Esc on the
/// controlling side, before events are forwarded.
#[derive(Debug, Default)]
pub struct ReleaseChord {
    held: PressedTracker,
}

impl ReleaseChord {
    /// Feed a key event; returns true when the chord completes.
    pub fn observe(&mut self, ev: &InputEvent) -> bool {
        self.held.observe(ev);
        let held = |a: u32, b: u32| self.held.keys.contains(&a) || self.held.keys.contains(&b);
        matches!(
            ev,
            InputEvent::Key {
                usage: HID_ESCAPE,
                pressed: true
            }
        ) && held(HID_LEFT_CTRL, HID_RIGHT_CTRL)
            && held(HID_LEFT_ALT, HID_RIGHT_ALT)
            && held(HID_LEFT_SHIFT, HID_RIGHT_SHIFT)
    }

    pub fn reset(&mut self) {
        self.held = PressedTracker::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(usage: u32, pressed: bool) -> InputEvent {
        InputEvent::Key { usage, pressed }
    }

    #[test]
    fn tracker_releases_everything_still_held() {
        let mut t = PressedTracker::default();
        t.observe(&key(0x04, true));
        t.observe(&key(0x05, true));
        t.observe(&key(0x04, false));
        t.observe(&InputEvent::Button {
            code: BTN_LEFT,
            pressed: true,
        });
        t.observe(&key(0x05, true)); // repeat does not duplicate
        let rel = t.drain_releases();
        assert_eq!(
            rel,
            vec![
                InputEvent::Button {
                    code: BTN_LEFT,
                    pressed: false
                },
                key(0x05, false)
            ]
        );
        assert!(t.is_empty());
        assert!(t.drain_releases().is_empty());
    }

    #[test]
    fn release_chord_needs_all_modifiers() {
        let mut c = ReleaseChord::default();
        assert!(!c.observe(&key(HID_LEFT_CTRL, true)));
        assert!(!c.observe(&key(HID_LEFT_ALT, true)));
        assert!(!c.observe(&key(HID_ESCAPE, true)));
        assert!(!c.observe(&key(HID_ESCAPE, false)));
        assert!(!c.observe(&key(HID_RIGHT_SHIFT, true)));
        assert!(c.observe(&key(HID_ESCAPE, true)));
        c.reset();
        assert!(!c.observe(&key(HID_ESCAPE, true)));
    }
}
