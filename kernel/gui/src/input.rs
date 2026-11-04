//! Input, as the GUI takes it: a pointer that's at a place and pressed or not, and keys that move focus or act on
//! what has it. `Decoder` makes both from the events Hermes' input class gives, which are Linux's and virtio's: a
//! tablet's or touchscreen's absolute axes and its button, a mouse's relative moves, and a keyboard's keys.

use crate::geom::Point;

/// What a key does here, as LVGL's keypad keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    /// Clicks what has focus.
    Enter,
    /// Focus to the next in its group, or back.
    Next,
    Prev,
    Esc,
}

/// What the GUI is told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    Pointer { at: Point, pressed: bool },
    Key(Key),
}

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const BTN_LEFT: u16 = 0x110;
const BTN_TOUCH: u16 = 0x14a;
const KEY_ESC: u16 = 1;
const KEY_TAB: u16 = 15;
const KEY_ENTER: u16 = 28;
const KEY_SPACE: u16 = 57;
const KEY_UP: u16 = 103;
const KEY_LEFT: u16 = 105;
const KEY_RIGHT: u16 = 106;
const KEY_DOWN: u16 = 108;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;

/// The screen's size, and the range a device's absolute axes cover, which is QEMU's 0 to 0x7fff for its tablets
/// unless the device says otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Calibration {
    pub width: i32,
    pub height: i32,
    pub x_range: (i32, i32),
    pub y_range: (i32, i32),
}

impl Calibration {
    pub const fn qemu(width: i32, height: i32) -> Self {
        Calibration {
            width,
            height,
            x_range: (0, 0x7fff),
            y_range: (0, 0x7fff),
        }
    }

    /// Where on the screen an axis's value is: its range spread over the pixels, as QEMU spreads the pixels over it.
    fn scale(value: i32, (min, max): (i32, i32), pixels: i32) -> i32 {
        let span = i64::from(max) - i64::from(min) + 1;
        let at = (i64::from(value) - i64::from(min)) * i64::from(pixels) / span.max(1);
        (at as i32).clamp(0, pixels - 1)
    }

    /// The axis value for the middle of a pixel: what the bench sends to touch it.
    pub fn axis_for(pixel: i32, (min, max): (i32, i32), pixels: i32) -> i32 {
        let span = i64::from(max) - i64::from(min) + 1;
        (i64::from(min) + (2 * i64::from(pixel) + 1) * span / (2 * i64::from(pixels))) as i32
    }
}

/// Turns a device's events into the GUI's input. A pointer's report counts at its end, at `EV_SYN`, so that a move
/// and a press in one report are one.
#[derive(Clone, Copy, Debug)]
pub struct Decoder {
    calibration: Calibration,
    at: Point,
    pressed: bool,
    pointer_changed: bool,
    shift: bool,
}

impl Decoder {
    pub const fn new(calibration: Calibration) -> Self {
        Decoder {
            calibration,
            at: Point::new(0, 0),
            pressed: false,
            pointer_changed: false,
            shift: false,
        }
    }

    pub fn set_calibration(&mut self, calibration: Calibration) {
        self.calibration = calibration;
    }

    /// One event, of a type, code and value. Gives what it amounts to, if it finishes anything.
    pub fn event(&mut self, kind: u16, code: u16, value: i32) -> Option<Input> {
        let c = &self.calibration;
        match (kind, code) {
            (EV_ABS, ABS_X) => {
                self.at.x = Calibration::scale(value, c.x_range, c.width);
                self.pointer_changed = true;
            }
            (EV_ABS, ABS_Y) => {
                self.at.y = Calibration::scale(value, c.y_range, c.height);
                self.pointer_changed = true;
            }
            (EV_REL, REL_X) => {
                self.at.x = (self.at.x + value).clamp(0, c.width - 1);
                self.pointer_changed = true;
            }
            (EV_REL, REL_Y) => {
                self.at.y = (self.at.y + value).clamp(0, c.height - 1);
                self.pointer_changed = true;
            }
            (EV_KEY, BTN_LEFT | BTN_TOUCH) => {
                self.pressed = value != 0;
                self.pointer_changed = true;
            }
            (EV_KEY, KEY_LEFTSHIFT | KEY_RIGHTSHIFT) => self.shift = value != 0,
            // Keys act as they go down, and again as they repeat.
            (EV_KEY, _) if value != 0 => {
                let key = match code {
                    KEY_UP => Key::Up,
                    KEY_DOWN => Key::Down,
                    KEY_LEFT => Key::Left,
                    KEY_RIGHT => Key::Right,
                    KEY_ENTER | KEY_SPACE => Key::Enter,
                    KEY_TAB if self.shift => Key::Prev,
                    KEY_TAB => Key::Next,
                    KEY_ESC => Key::Esc,
                    _ => return None,
                };
                return Some(Input::Key(key));
            }
            (EV_SYN, _) if self.pointer_changed => {
                self.pointer_changed = false;
                return Some(Input::Pointer {
                    at: self.at,
                    pressed: self.pressed,
                });
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tablet_report_is_one_pointer_input_at_its_end() {
        let mut decoder = Decoder::new(Calibration::qemu(320, 240));
        assert_eq!(decoder.event(EV_ABS, ABS_X, 0x4000), None);
        assert_eq!(decoder.event(EV_ABS, ABS_Y, 0x4000), None);
        assert_eq!(decoder.event(EV_KEY, BTN_LEFT, 1), None);
        assert_eq!(
            decoder.event(EV_SYN, 0, 0),
            Some(Input::Pointer {
                at: Point::new(160, 120),
                pressed: true
            })
        );
        // An empty report is nothing.
        assert_eq!(decoder.event(EV_SYN, 0, 0), None);
        decoder.event(EV_KEY, BTN_LEFT, 0);
        assert_eq!(
            decoder.event(EV_SYN, 0, 0),
            Some(Input::Pointer {
                at: Point::new(160, 120),
                pressed: false
            })
        );
    }

    #[test]
    fn every_pixel_survives_the_round_trip_through_an_axis() {
        let c = Calibration::qemu(320, 240);
        for x in 0..320 {
            let axis = Calibration::axis_for(x, c.x_range, c.width);
            assert!((0..=0x7fff).contains(&axis));
            assert_eq!(Calibration::scale(axis, c.x_range, c.width), x);
        }
        assert_eq!(Calibration::scale(0x7fff, c.y_range, 240), 239);
        assert_eq!(Calibration::scale(-5, c.y_range, 240), 0);
    }

    #[test]
    fn keys_go_down_once_and_shift_turns_tab_back() {
        let mut decoder = Decoder::new(Calibration::qemu(10, 10));
        assert_eq!(decoder.event(EV_KEY, KEY_TAB, 1), Some(Input::Key(Key::Next)));
        assert_eq!(decoder.event(EV_KEY, KEY_TAB, 0), None);
        decoder.event(EV_KEY, KEY_LEFTSHIFT, 1);
        assert_eq!(decoder.event(EV_KEY, KEY_TAB, 1), Some(Input::Key(Key::Prev)));
        decoder.event(EV_KEY, KEY_LEFTSHIFT, 0);
        assert_eq!(decoder.event(EV_KEY, KEY_RIGHT, 2), Some(Input::Key(Key::Right)));
        assert_eq!(decoder.event(EV_KEY, 30, 1), None);
        // A key's report has an end too, which isn't a pointer's.
        assert_eq!(decoder.event(EV_SYN, 0, 0), None);
    }

    #[test]
    fn a_mouse_moves_by_steps_and_stays_on_the_screen() {
        let mut decoder = Decoder::new(Calibration::qemu(100, 50));
        decoder.event(EV_REL, REL_X, 30);
        decoder.event(EV_REL, REL_Y, 500);
        assert_eq!(
            decoder.event(EV_SYN, 0, 0),
            Some(Input::Pointer {
                at: Point::new(30, 49),
                pressed: false
            })
        );
    }
}
