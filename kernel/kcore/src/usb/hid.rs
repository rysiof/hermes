//! A keyboard's boot protocol, from appendix B of HID 1.11: 8-byte reports of the modifiers and up to six
//! keys held, turned into presses and releases in the input subsystem's codes, which are Linux's.

use super::request_type::{CLASS, INTERFACE};
use super::{Pipes, Setup, UsbError};
use crate::input::{EV_KEY, Event};

const SET_IDLE: u8 = 0x0a;
const SET_PROTOCOL: u8 = 0x0b;
const BOOT_PROTOCOL: u16 = 0;
pub const REPORT_LENGTH: usize = 8;
/// What a keyboard puts in every key's place when more are held than it can tell apart.
const ROLLOVER: u8 = 0x01;

/// HID's keyboard usages from 0x04, as Linux's `hid_keyboard` table has them.
const USAGES: [u8; 0x6c] = [
    0, 0, 0, 0, 30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, //
    50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44, 2, 3, //
    4, 5, 6, 7, 8, 9, 10, 11, 28, 1, 14, 15, 57, 12, 13, 26, //
    27, 43, 43, 39, 40, 41, 51, 52, 53, 58, 59, 60, 61, 62, 63, 64, //
    65, 66, 67, 68, 87, 88, 99, 70, 119, 110, 102, 104, 111, 107, 109, 106, //
    105, 108, 103, 69, 98, 55, 74, 78, 96, 79, 80, 81, 75, 76, 77, 71, //
    72, 73, 82, 83, 86, 127, 116, 117, 183, 184, 185, 186,
];

/// The modifiers' bits, from left control, as keys.
const MODIFIERS: [u16; 8] = [29, 42, 56, 125, 97, 54, 100, 126];

/// The key a usage is, if it's one with a code.
pub fn key_code(usage: u8) -> Option<u16> {
    let code = *USAGES.get(usize::from(usage))?;
    (code != 0).then_some(u16::from(code))
}

/// Puts a keyboard in the boot protocol, and has it report only when something changes.
pub fn start_boot_keyboard<P: Pipes>(pipes: &mut P, interface: u8) -> Result<(), UsbError> {
    let index = u16::from(interface);
    pipes.control_out(
        Setup::new(CLASS | INTERFACE, SET_PROTOCOL, BOOT_PROTOCOL, index, 0),
        &[],
    )?;
    // Optional for a keyboard to do, so one that refuses is still used.
    match pipes.control_out(Setup::new(CLASS | INTERFACE, SET_IDLE, 0, index, 0), &[]) {
        Ok(()) | Err(UsbError::Stall) => Ok(()),
        Err(error) => Err(error),
    }
}

/// What a keyboard last said was held.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BootKeyboard {
    held: [u8; REPORT_LENGTH],
}

impl BootKeyboard {
    pub const fn new() -> Self {
        Self {
            held: [0; REPORT_LENGTH],
        }
    }

    /// The events a report makes: releases, then presses, then the end of the report if there were
    /// any. A report too short to be one, or saying more keys were held than it can tell, changes nothing.
    pub fn report(&mut self, report: &[u8], mut emit: impl FnMut(Event)) {
        if report.len() < REPORT_LENGTH {
            return;
        }
        let report: [u8; REPORT_LENGTH] = report[..REPORT_LENGTH].try_into().unwrap_or([0; REPORT_LENGTH]);
        if report[2..].contains(&ROLLOVER) {
            return;
        }
        let mut any = false;
        let mut send = |code: u16, pressed: bool| {
            any = true;
            emit(Event {
                kind: EV_KEY,
                code,
                value: pressed as i32,
            });
        };
        let changed = self.held[0] ^ report[0];
        for (bit, code) in MODIFIERS.iter().enumerate() {
            if changed & 1 << bit != 0 && report[0] & 1 << bit == 0 {
                send(*code, false);
            }
        }
        for &usage in &self.held[2..] {
            if usage > ROLLOVER
                && !report[2..].contains(&usage)
                && let Some(code) = key_code(usage)
            {
                send(code, false);
            }
        }
        for (bit, code) in MODIFIERS.iter().enumerate() {
            if changed & 1 << bit != 0 && report[0] & 1 << bit != 0 {
                send(*code, true);
            }
        }
        for &usage in &report[2..] {
            if usage > ROLLOVER
                && !self.held[2..].contains(&usage)
                && let Some(code) = key_code(usage)
            {
                send(code, true);
            }
        }
        self.held = report;
        if any {
            emit(Event::sync());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{KEY_A, KEY_B};
    use std::vec::Vec;

    fn events(keyboard: &mut BootKeyboard, report: [u8; 8]) -> Vec<Event> {
        let mut out = Vec::new();
        keyboard.report(&report, |event| out.push(event));
        out
    }

    const KEY_LEFTSHIFT: u16 = 42;

    #[test]
    fn a_press_and_its_release() {
        let mut keyboard = BootKeyboard::new();
        assert_eq!(
            events(&mut keyboard, [0, 0, 4, 0, 0, 0, 0, 0]),
            [Event::key(KEY_A, true), Event::sync()]
        );
        // The same report again is nothing new.
        assert_eq!(events(&mut keyboard, [0, 0, 4, 0, 0, 0, 0, 0]), []);
        assert_eq!(
            events(&mut keyboard, [0, 0, 0, 0, 0, 0, 0, 0]),
            [Event::key(KEY_A, false), Event::sync()]
        );
    }

    #[test]
    fn keys_held_together_come_and_go_by_themselves() {
        let mut keyboard = BootKeyboard::new();
        events(&mut keyboard, [0, 0, 4, 0, 0, 0, 0, 0]);
        // B joins A, in another place in the report: only B is new.
        assert_eq!(
            events(&mut keyboard, [0, 0, 5, 4, 0, 0, 0, 0]),
            [Event::key(KEY_B, true), Event::sync()]
        );
        assert_eq!(
            events(&mut keyboard, [0, 0, 5, 0, 0, 0, 0, 0]),
            [Event::key(KEY_A, false), Event::sync()]
        );
    }

    #[test]
    fn modifiers_are_keys() {
        let mut keyboard = BootKeyboard::new();
        assert_eq!(
            events(&mut keyboard, [0x02, 0, 4, 0, 0, 0, 0, 0]),
            [Event::key(KEY_LEFTSHIFT, true), Event::key(KEY_A, true), Event::sync()]
        );
        assert_eq!(
            events(&mut keyboard, [0, 0, 0, 0, 0, 0, 0, 0]),
            [
                Event::key(KEY_LEFTSHIFT, false),
                Event::key(KEY_A, false),
                Event::sync()
            ]
        );
    }

    #[test]
    fn rollover_and_short_reports_change_nothing() {
        let mut keyboard = BootKeyboard::new();
        events(&mut keyboard, [0, 0, 4, 0, 0, 0, 0, 0]);
        assert_eq!(events(&mut keyboard, [0, 0, 1, 1, 1, 1, 1, 1]), []);
        let mut out = Vec::new();
        keyboard.report(&[0, 0, 0], |event| out.push(event));
        assert_eq!(out, []);
        // A is still held, as far as anyone knows.
        assert_eq!(
            events(&mut keyboard, [0, 0, 0, 0, 0, 0, 0, 0]),
            [Event::key(KEY_A, false), Event::sync()]
        );
    }

    #[test]
    fn codes_are_linuxs() {
        assert_eq!(key_code(0x04), Some(KEY_A));
        assert_eq!(key_code(0x05), Some(KEY_B));
        assert_eq!(key_code(0x28), Some(28)); // Enter
        assert_eq!(key_code(0x1e), Some(2)); // 1
        assert_eq!(key_code(0x00), None);
        assert_eq!(key_code(0xff), None);
    }
}
