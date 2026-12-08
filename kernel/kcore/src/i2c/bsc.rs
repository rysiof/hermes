//! Broadcom's BSC, the I2C controller of the BCM2835 to BCM2711, `brcm,bcm2711-i2c`, as Zephyr's `i2c_bcm2711`,
//! polled. A transfer is cut into segments where its direction changes, as `I2cBus` has it; each segment is one
//! START, its address, and DLEN bytes through the FIFO, with the controller sending a STOP when DLEN runs out.
//! So messages in one direction go out as one stream, as they should, but a change of direction is a STOP and
//! a START rather than a repeated START: the BSC can only do one by starting the next segment in the moment
//! between the last byte going and the STOP, which Linux times and Zephyr doesn't, and neither does this.
//!
//! ERR is a NACK, of the address or a byte: which it was is told apart by whether any byte had gone. CLKT is a
//! target holding the clock too long.

use super::{I2cError, I2cMsg, check_transfer};
use crate::regs::Regs;

pub const C: usize = 0x00;
pub const S: usize = 0x04;
pub const DLEN: usize = 0x08;
pub const A: usize = 0x0c;
pub const FIFO: usize = 0x10;
pub const DIV: usize = 0x14;
pub const DEL: usize = 0x18;

pub const C_READ: u32 = 1 << 0;
pub const C_CLEAR: u32 = 1 << 4;
pub const C_ST: u32 = 1 << 7;
pub const C_I2CEN: u32 = 1 << 15;

pub const S_TA: u32 = 1 << 0;
pub const S_DONE: u32 = 1 << 1;
pub const S_TXD: u32 = 1 << 4;
pub const S_RXD: u32 = 1 << 5;
pub const S_ERR: u32 = 1 << 8;
pub const S_CLKT: u32 = 1 << 9;

/// DLEN's sixteen bits.
const MAX_SEGMENT: usize = 0xffff;

pub struct Bsc<R> {
    regs: R,
    /// How many times to look at S for something, before deciding it isn't coming.
    polls: u32,
}

impl<R: Regs> Bsc<R> {
    pub const fn new(regs: R, polls: u32) -> Self {
        Self { regs, polls }
    }

    /// The divider for `bitrate` from the core clock, `core_hz`, with the edges' delays a quarter of it either way,
    /// as Zephyr's sets them; and the controller idle.
    pub fn init(&mut self, core_hz: u32, bitrate: u32) {
        let divider = core_hz / bitrate;
        self.regs.write(DIV, divider);
        self.regs.write(DEL, ((divider / 4) << 16) | (divider / 4));
        self.reset();
    }

    /// The FIFO emptied, and DONE, ERR and CLKT cleared, which is how Zephyr's ends each transfer.
    fn reset(&mut self) {
        self.regs.write(C, C_CLEAR);
        self.regs.write(S, S_CLKT | S_ERR | S_DONE);
    }

    /// A transfer that never finished, with the controller still thinking it's going: disabled, and waited for, a
    /// bounded time, to say it's no longer active, so that the next transfer starts from idle.
    fn abort(&mut self) {
        self.regs.write(C, 0);
        for _ in 0..self.polls {
            if self.regs.read(S) & S_TA == 0 {
                return;
            }
        }
    }

    /// Waits for any of `wanted` in S, or for a failure.
    fn wait(&mut self, wanted: u32, moved: usize) -> Result<u32, I2cError> {
        for _ in 0..self.polls {
            let status = self.regs.read(S);
            if status & S_CLKT != 0 {
                return Err(I2cError::Timeout);
            }
            if status & S_ERR != 0 {
                return Err(if moved == 0 {
                    I2cError::AddressNack
                } else {
                    I2cError::DataNack
                });
            }
            if status & wanted != 0 {
                return Ok(status);
            }
        }
        Err(I2cError::Timeout)
    }

    fn segment(&mut self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let read = matches!(messages.first(), Some(I2cMsg::Read(_)));
        let length: usize = messages
            .iter()
            .map(|message| match message {
                I2cMsg::Write(data) => data.len(),
                I2cMsg::Read(buffer) => buffer.len(),
            })
            .sum();
        if length > MAX_SEGMENT {
            return Err(I2cError::Unsupported);
        }
        self.regs.write(A, u32::from(address));
        self.regs.write(DLEN, length as u32);
        self.regs.write(C, C_I2CEN | C_ST | if read { C_READ } else { 0 });
        let mut moved = 0;
        for message in messages.iter_mut() {
            match message {
                I2cMsg::Write(data) => {
                    for byte in data.iter() {
                        self.wait(S_TXD, moved)?;
                        self.regs.write(FIFO, u32::from(*byte));
                        moved += 1;
                    }
                }
                I2cMsg::Read(buffer) => {
                    for byte in buffer.iter_mut() {
                        self.wait(S_RXD, moved)?;
                        *byte = self.regs.read(FIFO) as u8;
                        moved += 1;
                    }
                }
            }
        }
        self.wait(S_DONE, moved)?;
        Ok(())
    }

    pub fn transfer(&mut self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        check_transfer(address, messages)?;
        self.reset();
        let mut rest = messages;
        let mut result = Ok(());
        while !rest.is_empty() {
            let read = matches!(rest[0], I2cMsg::Read(_));
            let end = rest
                .iter()
                .position(|message| matches!(message, I2cMsg::Read(_)) != read)
                .unwrap_or(rest.len());
            let (segment, after) = rest.split_at_mut(end);
            result = self.segment(address, segment);
            if result == Err(I2cError::Timeout) {
                self.abort();
            }
            self.reset();
            if result.is_err() {
                break;
            }
            rest = after;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::format;
    use std::string::String;
    use std::vec;
    use std::vec::Vec;

    /// QEMU's `bcm2835_i2c`, in front of one target at `TARGET` that keeps what it's sent and answers reads with
    /// bytes counting up from `next`: ST starts a transfer, a NACK of the address is ERR at once, every byte goes
    /// straight through the FIFO, and DLEN reaching zero is DONE and a STOP.
    const TARGET: u8 = 0x50;

    #[derive(Default)]
    struct Model {
        c: u32,
        s: u32,
        dlen: u32,
        a: u32,
        div: u32,
        del: u32,
        /// Bytes the target took, and each STOP and START, as `S` and `P`.
        log: Vec<String>,
        next: u8,
        /// The target stops acknowledging after this many bytes written.
        nack_after: Option<usize>,
        written: usize,
        /// The target holds the clock low too long, which is CLKT as soon as it's started.
        stretched: bool,
    }

    impl Model {
        fn finish(&mut self) {
            self.log.push("P".into());
            self.s = self.s & !(S_TA | S_TXD | S_RXD) | S_DONE;
        }
    }

    impl Regs for &mut Model {
        fn read(&mut self, offset: usize) -> u32 {
            match offset {
                C => self.c,
                S => self.s,
                DLEN => self.dlen,
                A => self.a,
                DIV => self.div,
                DEL => self.del,
                FIFO => {
                    assert!(self.s & S_RXD != 0, "an empty FIFO read");
                    let byte = self.next;
                    self.next += 1;
                    self.dlen -= 1;
                    if self.dlen == 0 {
                        self.finish();
                    }
                    u32::from(byte)
                }
                _ => panic!("read of {offset:#x}"),
            }
        }

        fn write(&mut self, offset: usize, value: u32) {
            match offset {
                C => {
                    self.c = value & !C_ST;
                    if value & C_I2CEN == 0 {
                        self.s &= !S_TA;
                    }
                    if value & C_ST != 0 && self.stretched {
                        self.s |= S_TA | S_TXD | S_CLKT;
                    } else if value & C_ST != 0 {
                        assert!(value & C_I2CEN != 0, "started while disabled");
                        let read = value & C_READ != 0;
                        self.log
                            .push(format!("S{:02x}{}", self.a, if read { 'r' } else { 'w' }));
                        if self.a != u32::from(TARGET) {
                            self.s |= S_ERR;
                        }
                        self.s |= S_TA | if read { S_RXD } else { S_TXD };
                        if self.dlen == 0 {
                            self.finish();
                        }
                    }
                }
                S => self.s &= !(value & (S_DONE | S_ERR | S_CLKT)),
                DLEN => self.dlen = value,
                A => self.a = value,
                DIV => self.div = value,
                DEL => self.del = value,
                FIFO => {
                    assert!(self.s & S_TXD != 0, "a full FIFO written");
                    if self.nack_after == Some(self.written) {
                        self.s |= S_ERR;
                    } else {
                        self.log.push(format!("{value:02x}"));
                        self.written += 1;
                        self.dlen -= 1;
                    }
                    if self.dlen == 0 {
                        self.finish();
                    }
                }
                _ => panic!("write of {offset:#x}"),
            }
        }
    }

    #[test]
    fn its_clock_from_the_core_clocks_and_its_edges_a_quarter() {
        let mut model = Model::default();
        Bsc::new(&mut model, 100).init(500_000_000, 100_000);
        assert_eq!((model.div, model.del), (5000, 1250 << 16 | 1250));
    }

    #[test]
    fn writes_in_one_direction_are_one_stream() {
        let mut model = Model::default();
        let mut bsc = Bsc::new(&mut model, 100);
        bsc.transfer(TARGET, &mut [I2cMsg::Write(&[1, 2]), I2cMsg::Write(&[3])])
            .unwrap();
        assert_eq!(model.log, ["S50w", "01", "02", "03", "P"]);
        assert_eq!(model.s & (S_DONE | S_ERR), 0, "left clean");
    }

    #[test]
    fn a_write_then_a_read_is_two_segments() {
        let mut model = Model {
            next: 0x40,
            ..Model::default()
        };
        let mut buffer = [0; 3];
        Bsc::new(&mut model, 100)
            .transfer(TARGET, &mut [I2cMsg::Write(&[7]), I2cMsg::Read(&mut buffer)])
            .unwrap();
        assert_eq!(buffer, [0x40, 0x41, 0x42]);
        assert_eq!(model.log, ["S50w", "07", "P", "S50r", "P"]);
    }

    #[test]
    fn nobody_there_is_an_address_nack_and_a_probe_says_so() {
        let mut model = Model::default();
        let mut bsc = Bsc::new(&mut model, 100);
        assert_eq!(
            bsc.transfer(0x51, &mut [I2cMsg::Write(&[1])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(bsc.transfer(TARGET, &mut [I2cMsg::Write(&[])]), Ok(()));
        assert_eq!(
            bsc.transfer(0x51, &mut [I2cMsg::Write(&[])]),
            Err(I2cError::AddressNack)
        );
        let mut buffer = [0; 1];
        assert_eq!(
            bsc.transfer(0x51, &mut [I2cMsg::Read(&mut buffer)]),
            Err(I2cError::AddressNack)
        );
        drop(bsc);
        assert_eq!(model.s & S_ERR, 0, "cleared after");
    }

    #[test]
    fn a_byte_refused_part_way_is_a_data_nack_and_ends_it() {
        let mut model = Model {
            nack_after: Some(1),
            ..Model::default()
        };
        let mut buffer = [0; 1];
        let result =
            Bsc::new(&mut model, 100).transfer(TARGET, &mut [I2cMsg::Write(&[1, 2, 3]), I2cMsg::Read(&mut buffer)]);
        assert_eq!(result, Err(I2cError::DataNack));
        assert!(!model.log.iter().any(|entry| entry == "S50r"), "it went on to the read");
    }

    #[test]
    fn a_controller_that_never_finishes_times_out() {
        /// Takes everything, and never says DONE, staying active until it's disabled, after a few looks.
        #[derive(Default)]
        struct Stuck {
            active: bool,
            stopping: u32,
            stopped_while_disabled: bool,
            c: u32,
        }
        impl Regs for &mut Stuck {
            fn read(&mut self, offset: usize) -> u32 {
                if offset != S {
                    return 0;
                }
                if self.stopping > 0 {
                    self.stopping -= 1;
                    if self.stopping == 0 {
                        self.active = false;
                        self.stopped_while_disabled = self.c & C_I2CEN == 0;
                    }
                }
                S_TXD | if self.active { S_TA } else { 0 }
            }
            fn write(&mut self, offset: usize, value: u32) {
                if offset == C {
                    self.c = value;
                    if value & C_ST != 0 {
                        self.active = true;
                    } else if value & C_I2CEN == 0 && self.active {
                        self.stopping = 3;
                    }
                }
            }
        }
        let mut stuck = Stuck::default();
        assert_eq!(
            Bsc::new(&mut stuck, 100).transfer(TARGET, &mut [I2cMsg::Write(&[1])]),
            Err(I2cError::Timeout)
        );
        assert!(!stuck.active, "left active for the next transfer");
        assert!(stuck.stopped_while_disabled);
    }

    #[test]
    fn a_clock_held_low_is_a_timeout_and_is_cleared_after() {
        let mut model = Model {
            stretched: true,
            ..Model::default()
        };
        let result = Bsc::new(&mut model, 100).transfer(TARGET, &mut [I2cMsg::Write(&[1])]);
        assert_eq!(result, Err(I2cError::Timeout));
        assert_eq!(model.s & (S_CLKT | S_TA), 0, "CLKT cleared, and the controller idle");
    }

    #[test]
    fn what_cant_be_done_isnt_started() {
        let mut model = Model::default();
        let mut bsc = Bsc::new(&mut model, 100);
        let mut empty = [0; 0];
        assert_eq!(
            bsc.transfer(TARGET, &mut [I2cMsg::Read(&mut empty)]),
            Err(I2cError::InvalidMessage)
        );
        assert_eq!(
            bsc.transfer(0x80, &mut [I2cMsg::Write(&[1])]),
            Err(I2cError::InvalidMessage)
        );
        let big = vec![0; MAX_SEGMENT + 1];
        assert_eq!(
            bsc.transfer(TARGET, &mut [I2cMsg::Write(&big)]),
            Err(I2cError::Unsupported)
        );
        drop(bsc);
        assert!(model.log.is_empty());
    }
}
