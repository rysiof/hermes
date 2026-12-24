//! A PS/2 keyboard as an input device: scan code set 2, which is what a keyboard sends when nothing's
//! translating it, made into key events with Linux's codes, as every other input device here gives.
//!
//! A key's make code is one byte, or `E0` and a byte for the keys the 101-key layout added; its break code
//! is the same with `F0` before the last byte. Two keys are odder. Print Screen comes wrapped in a shift that
//! was never pressed, `E0 12`, which is passed over. Pause sends eight bytes on its way down, starting `E1`,
//! and nothing on its way up, so it's reported pressed and released at once. A byte lost on the wire takes what
//! had come of its code with it, and the next byte starts another: an `F0` whose key was lost doesn't release
//! the next one pressed.

use super::{Ps2, Ps2Error, command, reset, send};
use crate::input::Event;

const EXTENDED: u8 = 0xe0;
const RELEASE: u8 = 0xf0;
const PAUSE: u8 = 0xe1;
/// How many bytes follow `E1` in Pause's make code, which has no break code.
const PAUSE_REST: u8 = 7;
/// The shifts that weren't pressed, sent round Print Screen and the grey keys for old software's sake.
const FAKE_SHIFTS: [u8; 2] = [0x12, 0x59];

const SET_SCAN_CODE_SET: u8 = 0xf0;
const SET_2: u8 = 2;

pub const KEY_PAUSE: u16 = 119;

/// Set 2's one-byte codes, by code, as Linux's key codes: 0 where there's no key.
#[rustfmt::skip]
const PLAIN: [u8; 0x84] = [
    //0   1    2    3    4    5    6    7    8    9    a    b    c    d    e    f
    0,   67,  0,   63,  61,  59,  60,  88,  0,   68,  66,  64,  62,  15,  41,  0,   // 00
    0,   56,  42,  0,   29,  16,  2,   0,   0,   0,   44,  31,  30,  17,  3,   0,   // 10
    0,   46,  45,  32,  18,  5,   4,   0,   0,   57,  47,  33,  20,  19,  6,   0,   // 20
    0,   49,  48,  35,  34,  21,  7,   0,   0,   0,   50,  36,  22,  8,   9,   0,   // 30
    0,   51,  37,  23,  24,  11,  10,  0,   0,   52,  53,  38,  39,  25,  12,  0,   // 40
    0,   0,   40,  0,   26,  13,  0,   0,   58,  54,  28,  27,  0,   43,  0,   0,   // 50
    0,   86,  0,   0,   0,   0,   14,  0,   0,   79,  0,   75,  71,  0,   0,   0,   // 60
    82,  83,  80,  76,  77,  72,  1,   69,  87,  78,  81,  74,  55,  73,  70,  0,   // 70
    0,   0,   0,   65,                                                              // 80
];

/// The codes that come after `E0`, and their keys.
const EXTENDED_KEYS: [(u8, u16); 21] = [
    (0x11, 100), // right Alt
    (0x14, 97),  // right Ctrl
    (0x1f, 125), // left Meta
    (0x27, 126), // right Meta
    (0x2f, 127), // Menu
    (0x37, 116), // Power
    (0x3f, 142), // Sleep
    (0x4a, 98),  // keypad /
    (0x5a, 96),  // keypad Enter
    (0x5e, 143), // Wake
    (0x69, 107), // End
    (0x6b, 105), // Left
    (0x6c, 102), // Home
    (0x70, 110), // Insert
    (0x71, 111), // Delete
    (0x72, 108), // Down
    (0x74, 106), // Right
    (0x75, 103), // Up
    (0x7a, 109), // Page Down
    (0x7c, 99),  // Print Screen
    (0x7d, 104), // Page Up
];

/// The key a code is, with or without `E0` before it.
pub fn key_of(code: u8, extended: bool) -> Option<u16> {
    if extended {
        return EXTENDED_KEYS
            .iter()
            .find(|(candidate, _)| *candidate == code)
            .map(|(_, key)| *key);
    }
    match PLAIN.get(usize::from(code)) {
        Some(0) | None => None,
        Some(key) => Some(u16::from(*key)),
    }
}

/// Where a keyboard's bytes are in a key's code.
#[derive(Clone, Copy, Default, Debug)]
pub struct Set2 {
    extended: bool,
    release: bool,
    pause_left: u8,
    /// Codes that were no key's.
    unknown: u32,
    /// How many bytes the port had lost by the last one.
    damaged: u32,
}

impl Set2 {
    pub const fn new() -> Self {
        Self {
            extended: false,
            release: false,
            pause_left: 0,
            unknown: 0,
            damaged: 0,
        }
    }

    /// Takes the next byte from the keyboard, and gives `emit` the events it completes: a key and the end of
    /// its report. `damaged` is how many the port's lost by now, as [`Ps2::damaged`] has it.
    pub fn feed(&mut self, byte: u8, damaged: u32, emit: &mut dyn FnMut(Event)) {
        if damaged != self.damaged {
            self.damaged = damaged;
            self.pause_left = 0;
            self.clear();
        }
        if self.pause_left != 0 {
            self.pause_left -= 1;
            if self.pause_left == 0 {
                emit(Event::key(KEY_PAUSE, true));
                emit(Event::sync());
                emit(Event::key(KEY_PAUSE, false));
                emit(Event::sync());
            }
            return;
        }
        match byte {
            PAUSE => {
                self.clear();
                self.pause_left = PAUSE_REST;
            }
            EXTENDED => self.extended = true,
            RELEASE => self.release = true,
            // Answers to commands, and a keyboard's complaints, which aren't keys: the start of a code is lost
            // with them.
            0x00 | 0xaa | 0xee | 0xfa..=0xff => self.clear(),
            code => {
                let (extended, release) = (self.extended, self.release);
                self.clear();
                if extended && FAKE_SHIFTS.contains(&code) {
                    return;
                }
                match key_of(code, extended) {
                    Some(key) => {
                        emit(Event::key(key, !release));
                        emit(Event::sync());
                    }
                    None => self.unknown += 1,
                }
            }
        }
    }

    fn clear(&mut self) {
        self.extended = false;
        self.release = false;
    }

    pub fn unknown(&self) -> u32 {
        self.unknown
    }
}

/// Resets the keyboard, puts it in scan code set 2 and checks it's there, and has it scan. The port's left
/// with no callback, for the caller to set.
pub fn start(port: &dyn Ps2) -> Result<(), Ps2Error> {
    port.config(None)?;
    reset(port)?;
    send(port, SET_SCAN_CODE_SET)?;
    send(port, SET_2)?;
    // With 0 it says which it's using, after its acknowledgement.
    send(port, SET_SCAN_CODE_SET)?;
    send(port, 0)?;
    if port.read()? != SET_2 {
        return Err(Ps2Error::Unsupported);
    }
    send(port, command::ENABLE)
}
