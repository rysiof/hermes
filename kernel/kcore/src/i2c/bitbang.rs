//! I2C by moving the two lines by hand, from the I2C-bus specification (NXP UM10204). All it needs
//! is `I2cLines`, so that it runs on the host against a model of the wires.
//!
//! Both lines are open drain: "high" means letting go of the line, which something else can still
//! hold low. Reading a line says what it really is.

use super::{I2cError, I2cMsg, check_transfer};

pub trait I2cLines {
    fn set_scl(&mut self, high: bool);
    fn set_sda(&mut self, high: bool);
    fn read_scl(&mut self) -> bool;
    fn read_sda(&mut self) -> bool;
    /// Waits for a quarter of the bus's clock period, or as near as it can.
    fn delay(&mut self);
}

/// How long a target can stretch the clock. It's in polls, with a delay each, so about 10000 quarter
/// periods: 25 ms at the standard 100 kHz, which is the SMBus limit.
const STRETCH_POLLS: u32 = 10_000;

/// What the specification gives to free a target that was part way through sending when things
/// went wrong: nine clocks, with a stop if it lets go.
const RECOVERY_CLOCKS: u32 = 9;

pub struct BitBang<L> {
    lines: L,
}

impl<L: I2cLines> BitBang<L> {
    pub const fn new(lines: L) -> Self {
        Self { lines }
    }

    pub fn lines(&mut self) -> &mut L {
        &mut self.lines
    }

    fn clock_high(&mut self) -> Result<(), I2cError> {
        self.lines.set_scl(true);
        for _ in 0..STRETCH_POLLS {
            if self.lines.read_scl() {
                self.lines.delay();
                return Ok(());
            }
            self.lines.delay();
        }
        Err(I2cError::Timeout)
    }

    fn clock_low(&mut self) {
        self.lines.set_scl(false);
        self.lines.delay();
    }

    /// A START, or a repeated one: data falling while the clock is high.
    fn start(&mut self) -> Result<(), I2cError> {
        self.lines.set_sda(true);
        self.lines.delay();
        self.clock_high()?;
        if !self.lines.read_sda() {
            return Err(I2cError::ArbitrationLost);
        }
        self.lines.set_sda(false);
        self.lines.delay();
        self.clock_low();
        Ok(())
    }

    /// A STOP: data rising while the clock is high.
    fn stop(&mut self) -> Result<(), I2cError> {
        self.lines.set_sda(false);
        self.lines.delay();
        self.clock_high()?;
        self.lines.set_sda(true);
        self.lines.delay();
        Ok(())
    }

    fn write_bit(&mut self, bit: bool) -> Result<(), I2cError> {
        self.lines.set_sda(bit);
        self.lines.delay();
        self.clock_high()?;
        // Whoever pulls the line low while it's let go has won it, and this controller has to stop.
        if bit && !self.lines.read_sda() {
            return Err(I2cError::ArbitrationLost);
        }
        self.clock_low();
        Ok(())
    }

    fn read_bit(&mut self) -> Result<bool, I2cError> {
        self.lines.set_sda(true);
        self.lines.delay();
        self.clock_high()?;
        let bit = self.lines.read_sda();
        self.clock_low();
        Ok(bit)
    }

    /// True if the byte was acknowledged.
    fn write_byte(&mut self, byte: u8) -> Result<bool, I2cError> {
        for shift in (0..8).rev() {
            self.write_bit(byte >> shift & 1 != 0)?;
        }
        Ok(!self.read_bit()?)
    }

    fn read_byte(&mut self, acknowledge: bool) -> Result<u8, I2cError> {
        let mut byte = 0;
        for _ in 0..8 {
            byte = byte << 1 | u8::from(self.read_bit()?);
        }
        self.write_bit(!acknowledge)?;
        Ok(byte)
    }

    /// Frees the bus if a target is holding data low, as one does when its controller went away part
    /// way through a read. It keeps that up for as long as it gets clocks to send the byte with.
    pub fn recover(&mut self) -> Result<(), I2cError> {
        self.lines.set_sda(true);
        self.lines.set_scl(true);
        self.lines.delay();
        if self.lines.read_sda() {
            return Ok(());
        }
        for _ in 0..RECOVERY_CLOCKS {
            self.clock_low();
            self.clock_high()?;
            if self.lines.read_sda() {
                break;
            }
        }
        if !self.lines.read_sda() {
            return Err(I2cError::BusStuck);
        }
        // Its state machine may still be mid-byte, so tell it the transfer is over.
        self.clock_low();
        self.stop()
    }

    fn run(&mut self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        let mut reading = None;
        for index in 0..messages.len() {
            let is_read = matches!(messages[index], I2cMsg::Read(_));
            if reading != Some(is_read) {
                self.start()?;
                if !self.write_byte(address << 1 | u8::from(is_read))? {
                    return Err(I2cError::AddressNack);
                }
                reading = Some(is_read);
            }
            // Only the last byte of a run of reads goes unacknowledged, which is how a target knows
            // to let go of the line for what comes next.
            let read_follows = matches!(messages.get(index + 1), Some(I2cMsg::Read(_)));
            match &mut messages[index] {
                I2cMsg::Write(data) => {
                    for byte in data.iter() {
                        if !self.write_byte(*byte)? {
                            return Err(I2cError::DataNack);
                        }
                    }
                }
                I2cMsg::Read(buffer) => {
                    let last = buffer.len() - 1;
                    for (at, byte) in buffer.iter_mut().enumerate() {
                        *byte = self.read_byte(at != last || read_follows)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn transfer(&mut self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
        check_transfer(address, messages)?;
        self.recover()?;
        let result = self.run(address, messages);
        match result {
            // It isn't this controller's bus any more, so it only lets go.
            Err(I2cError::ArbitrationLost) => {
                self.lines.set_sda(true);
                self.lines.set_scl(true);
                result
            }
            Err(error) => {
                // Don't let a failed STOP hide what went wrong first.
                let _ = self.stop();
                Err(error)
            }
            Ok(()) => self.stop(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::sim::{At24Params, At24Target, WireBus};
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    fn params() -> At24Params {
        At24Params {
            address: 0x50,
            page_size: 16,
            address_bytes: 2,
            write_cycle_polls: 0,
        }
    }

    fn bus() -> BitBang<WireBus<At24Target<[u8; 1024]>>> {
        BitBang::new(WireBus::new(At24Target::new([0xff; 1024], params())))
    }

    #[test]
    fn nothing_at_an_address_is_an_address_nack() {
        let mut bus = bus();
        assert_eq!(
            bus.transfer(0x51, &mut [I2cMsg::Write(&[1])]),
            Err(I2cError::AddressNack)
        );
        assert_eq!(bus.lines().stops(), 1, "a failed transfer still ends with a STOP");
        assert_eq!(bus.lines().violations(), 0);
    }

    #[test]
    fn a_probe_only_sends_the_address() {
        let mut bus = bus();
        bus.transfer(0x50, &mut [I2cMsg::Write(&[])]).unwrap();
        assert_eq!(bus.lines().target().commits(), 0);
    }

    #[test]
    fn nonsense_never_reaches_the_wires() {
        let mut bus = bus();
        assert_eq!(
            bus.transfer(0x80, &mut [I2cMsg::Write(&[])]),
            Err(I2cError::InvalidMessage)
        );
        assert_eq!(bus.transfer(0x50, &mut []), Err(I2cError::InvalidMessage));
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Read(&mut [])]),
            Err(I2cError::InvalidMessage)
        );
        assert_eq!(bus.lines().starts(), 0);
    }

    #[test]
    fn messages_of_one_direction_are_one_stream() {
        let mut bus = bus();
        bus.transfer(0x50, &mut [I2cMsg::Write(&[0, 4]), I2cMsg::Write(&[1, 2, 3])])
            .unwrap();
        assert_eq!(bus.lines().starts(), 1);
        let (mut one, mut two) = ([0; 1], [0; 2]);
        bus.transfer(
            0x50,
            &mut [I2cMsg::Write(&[0, 4]), I2cMsg::Read(&mut one), I2cMsg::Read(&mut two)],
        )
        .unwrap();
        assert_eq!(
            bus.lines().starts(),
            3,
            "a repeated START where it turned around, and not otherwise"
        );
        assert_eq!((one, two), ([1], [2, 3]));
        assert_eq!(bus.lines().violations(), 0);
    }

    #[test]
    fn a_stuck_target_is_cleared_by_clocking_it_out() {
        let mut bus = bus();
        bus.transfer(0x50, &mut [I2cMsg::Write(&[0, 0]), I2cMsg::Write(&[0])])
            .unwrap();
        // Part way through sending a zero, with its controller gone.
        bus.lines().hold_mid_read();
        assert!(!bus.lines().read_sda());
        let mut back = [0xaa];
        bus.transfer(0x50, &mut [I2cMsg::Write(&[0, 0]), I2cMsg::Read(&mut back)])
            .unwrap();
        assert_eq!(back, [0]);
    }

    #[test]
    fn a_line_held_low_for_good_is_reported() {
        let mut bus = bus();
        bus.lines().hold_sda_low(true);
        assert_eq!(bus.transfer(0x50, &mut [I2cMsg::Write(&[])]), Err(I2cError::BusStuck));
    }

    #[test]
    fn a_stretched_clock_is_waited_for_and_a_stuck_one_is_not() {
        let mut bus = bus();
        bus.lines().stretch(100);
        bus.transfer(0x50, &mut [I2cMsg::Write(&[])]).unwrap();
        assert!(bus.lines().stretches_waited() >= 100);
        bus.lines().stretch(u32::MAX);
        assert_eq!(bus.transfer(0x50, &mut [I2cMsg::Write(&[])]), Err(I2cError::Timeout));
    }

    #[test]
    fn losing_arbitration_lets_go_without_a_stop() {
        let mut bus = bus();
        // Another controller pulling data low from the second clock, as this one sends 0x50's second one.
        bus.lines().pull_sda_after_scl_rises(2);
        let stops = bus.lines().stops();
        assert_eq!(
            bus.transfer(0x50, &mut [I2cMsg::Write(&[])]),
            Err(I2cError::ArbitrationLost)
        );
        assert_eq!(bus.lines().stops(), stops);
    }

    /// Writes and reads at random through the wires, compared with a plain array, under the rule of
    /// the chip that a page wraps around.
    #[test]
    fn random_transfers_match_a_plain_memory() {
        for seed in 1..=4 {
            let mut rng = Rng::new(seed * 0x12c);
            let mut bus = bus();
            let mut model = vec![0xffu8; 1024];
            for _ in 0..800 {
                let at = rng.below(1024) as usize;
                if rng.below(2) == 0 {
                    let page = at / 16 * 16;
                    let room = page + 16 - at;
                    let length = rng.below(room as u64) as usize + 1;
                    let data: Vec<u8> = (0..length).map(|_| rng.next() as u8).collect();
                    let split = rng.below(length as u64 + 1) as usize;
                    let address = [(at >> 8) as u8, at as u8];
                    bus.transfer(
                        0x50,
                        &mut [
                            I2cMsg::Write(&address),
                            I2cMsg::Write(&data[..split]),
                            I2cMsg::Write(&data[split..]),
                        ],
                    )
                    .unwrap();
                    model[at..at + length].copy_from_slice(&data);
                } else {
                    let length = (rng.below(32) as usize + 1).min(1024 - at);
                    let mut back = vec![0; length];
                    let address = [(at >> 8) as u8, at as u8];
                    bus.transfer(0x50, &mut [I2cMsg::Write(&address), I2cMsg::Read(&mut back)])
                        .unwrap();
                    assert_eq!(back, model[at..at + length]);
                }
                assert_eq!(bus.lines().violations(), 0, "seed {seed}");
            }
        }
    }
}
