//! A PS/2 mouse as an input device: its packets of three bytes, or four from one with a wheel, made into
//! relative movements and buttons with Linux's codes.
//!
//! The first byte has the buttons, the signs of the two movements, whether either overflowed, and a bit
//! that's always set, which is all there is to tell where a packet starts: a first byte without it is thrown
//! away, so a stream joined part way through finds its place again. A movement's byte can have that bit too,
//! though, so losing a byte ends the packet it was in at once: when the port says one came damaged, and when
//! half a second goes by in the middle of a packet, whose bytes a mouse sends together. A mouse counts up as
//! it's pushed away; input events count down the screen, so Y is turned over. The wheel is Microsoft's
//! extension: a mouse that's set to 200, 100 and then 80 samples a second calls itself type 3 from then on,
//! and adds a fourth byte for it.

use super::{Ps2, Ps2Error, command, reset, send};
use crate::input::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_KEY, EV_REL, Event, REL_WHEEL, REL_X, REL_Y};

const SET_SAMPLE_RATE: u8 = 0xf3;
/// The sample rates that, set one after the other, turn a wheel on.
const WHEEL_KNOCK: [u8; 3] = [200, 100, 80];
/// What a mouse says it is after a reset, whatever else it can be asked to be.
const TYPE_PLAIN: u8 = 0;
const TYPE_WHEEL: u8 = 3;
/// How long after a packet's last byte the next can't be more of it, as Linux has it.
const PACKET_GAP_MS: u64 = 500;

const FIRST_LEFT: u8 = 1 << 0;
const FIRST_RIGHT: u8 = 1 << 1;
const FIRST_MIDDLE: u8 = 1 << 2;
const FIRST_ALWAYS: u8 = 1 << 3;
const FIRST_X_NEGATIVE: u8 = 1 << 4;
const FIRST_Y_NEGATIVE: u8 = 1 << 5;
const FIRST_OVERFLOW: u8 = 0b11 << 6;

const BUTTONS: [(u8, u16); 3] = [
    (FIRST_LEFT, BTN_LEFT),
    (FIRST_RIGHT, BTN_RIGHT),
    (FIRST_MIDDLE, BTN_MIDDLE),
];

/// Where a mouse's bytes are in a packet, and which buttons were last down.
#[derive(Clone, Copy, Debug)]
pub struct Packets {
    wheel: bool,
    bytes: [u8; 4],
    have: usize,
    buttons: u8,
    /// Bytes that couldn't have started a packet, packets that overflowed, and packets left unfinished.
    discarded: u32,
    /// How many bytes the port had lost by the last one, and when that was.
    damaged: u32,
    last_ms: u64,
}

impl Packets {
    pub const fn new(wheel: bool) -> Self {
        Self {
            wheel,
            bytes: [0; 4],
            have: 0,
            buttons: 0,
            discarded: 0,
            damaged: 0,
            last_ms: 0,
        }
    }

    fn movement(low: u8, negative: bool) -> i32 {
        i32::from(low) - if negative { 256 } else { 0 }
    }

    /// Takes the next byte from the mouse, and gives `emit` the events of the packet it completes, ending with
    /// the end of the report if there were any. `damaged` is how many the port's lost by now, as
    /// [`Ps2::damaged`] has it, and `now_ms` a clock's time.
    pub fn feed(&mut self, byte: u8, damaged: u32, now_ms: u64, emit: &mut dyn FnMut(Event)) {
        let late = now_ms.saturating_sub(self.last_ms) > PACKET_GAP_MS;
        self.last_ms = now_ms;
        if (damaged != self.damaged || late) && self.have != 0 {
            self.have = 0;
            self.discarded += 1;
        }
        self.damaged = damaged;
        if self.have == 0 && byte & FIRST_ALWAYS == 0 {
            self.discarded += 1;
            return;
        }
        self.bytes[self.have] = byte;
        self.have += 1;
        if self.have < if self.wheel { 4 } else { 3 } {
            return;
        }
        self.have = 0;
        let [first, x, y, z] = self.bytes;
        if first & FIRST_OVERFLOW != 0 {
            // How far it went is anyone's guess.
            self.discarded += 1;
            return;
        }
        let mut any = false;
        let mut report = |kind: u16, code: u16, value: i32| {
            emit(Event { kind, code, value });
            any = true;
        };
        let dx = Self::movement(x, first & FIRST_X_NEGATIVE != 0);
        let dy = Self::movement(y, first & FIRST_Y_NEGATIVE != 0);
        if dx != 0 {
            report(EV_REL, REL_X, dx);
        }
        if dy != 0 {
            report(EV_REL, REL_Y, -dy);
        }
        if self.wheel && z != 0 {
            report(EV_REL, REL_WHEEL, -i32::from(z as i8));
        }
        for (bit, code) in BUTTONS {
            if (first ^ self.buttons) & bit != 0 {
                report(EV_KEY, code, i32::from(first & bit != 0));
            }
        }
        self.buttons = first & (FIRST_LEFT | FIRST_RIGHT | FIRST_MIDDLE);
        if any {
            emit(Event::sync());
        }
    }

    pub fn discarded(&self) -> u32 {
        self.discarded
    }
}

/// Resets the mouse, asks for its wheel, and has it report. Says whether it has a wheel, and so sends four
/// bytes a packet. The port's left with no callback, for the caller to set.
pub fn start(port: &dyn Ps2) -> Result<bool, Ps2Error> {
    port.config(None)?;
    reset(port)?;
    // After its self-test a mouse says what it is, which a keyboard in its port doesn't, and it's a plain one
    // until it's asked for more.
    if port.read()? != TYPE_PLAIN {
        return Err(Ps2Error::Unsupported);
    }
    for rate in WHEEL_KNOCK {
        send(port, SET_SAMPLE_RATE)?;
        send(port, rate)?;
    }
    send(port, command::IDENTIFY)?;
    let wheel = port.read()? == TYPE_WHEEL;
    send(port, command::ENABLE)?;
    Ok(wheel)
}
