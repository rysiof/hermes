//! TI's TCA9546A and TCA9548A I2C switches, `ti,tca9546a` and `ti,tca9548a`, as Zephyr's `i2c_tca954x`: one byte
//! written to the switch's own address says which of its channels are joined to the bus it's on, a bit each. A
//! channel is a bus of its own, whose transfers go out on the parent once the switch has that channel, and only
//! that one: the switch is told again only when the channel changes, as Zephyr's remembers which it last chose.

use super::{I2cBus, I2cError, I2cMsg};

pub struct Switch {
    address: u8,
    channels: u8,
    /// What the switch was last told, if it was told at all and heard it.
    selected: Option<u8>,
}

impl Switch {
    pub const fn new(address: u8, channels: u8) -> Self {
        Self {
            address,
            channels,
            selected: None,
        }
    }

    /// No channel joined, as a reset leaves it.
    pub fn init(&mut self, parent: &dyn I2cBus) -> Result<(), I2cError> {
        self.select(parent, 0)
    }

    fn select(&mut self, parent: &dyn I2cBus, mask: u8) -> Result<(), I2cError> {
        if self.selected == Some(mask) {
            return Ok(());
        }
        // Not known until it's heard, so that a failure makes the next one say it again.
        self.selected = None;
        parent.write(self.address, &[mask])?;
        self.selected = Some(mask);
        Ok(())
    }

    /// A transfer on channel `channel`.
    pub fn transfer(
        &mut self,
        parent: &dyn I2cBus,
        channel: u8,
        address: u8,
        messages: &mut [I2cMsg],
    ) -> Result<(), I2cError> {
        if channel >= self.channels {
            return Err(I2cError::InvalidMessage);
        }
        self.select(parent, 1 << channel)?;
        parent.transfer(address, messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use std::vec::Vec;

    const SWITCH: u8 = 0x70;

    /// QEMU's `pca954x`: the switch's control byte, and one target behind each channel at 0x50, which answers
    /// with its channel's number, only while its channel's joined.
    #[derive(Default)]
    struct Bus {
        control: RefCell<u8>,
        /// Every control byte written.
        told: RefCell<Vec<u8>>,
        refuse: RefCell<bool>,
        /// Takes the control byte, and then says it didn't.
        garbled: RefCell<bool>,
    }

    impl I2cBus for Bus {
        fn transfer(&self, address: u8, messages: &mut [I2cMsg]) -> Result<(), I2cError> {
            match (address, &mut messages[0]) {
                (SWITCH, I2cMsg::Write(data)) => {
                    if *self.refuse.borrow() {
                        return Err(I2cError::DataNack);
                    }
                    *self.control.borrow_mut() = data[0];
                    self.told.borrow_mut().push(data[0]);
                    if *self.garbled.borrow() {
                        return Err(I2cError::DataNack);
                    }
                    Ok(())
                }
                (0x50, I2cMsg::Read(buffer)) => {
                    let control = *self.control.borrow();
                    if control.count_ones() != 1 {
                        return Err(I2cError::AddressNack);
                    }
                    buffer[0] = control.trailing_zeros() as u8;
                    Ok(())
                }
                _ => Err(I2cError::AddressNack),
            }
        }
    }

    fn read(switch: &mut Switch, bus: &Bus, channel: u8) -> Result<u8, I2cError> {
        let mut value = [0];
        switch.transfer(bus, channel, 0x50, &mut [I2cMsg::Read(&mut value)])?;
        Ok(value[0])
    }

    #[test]
    fn each_channel_reaches_its_own_target() {
        let bus = Bus::default();
        let mut switch = Switch::new(SWITCH, 8);
        switch.init(&bus).unwrap();
        assert_eq!(read(&mut switch, &bus, 3), Ok(3));
        assert_eq!(read(&mut switch, &bus, 7), Ok(7));
        assert_eq!(read(&mut switch, &bus, 0), Ok(0));
        assert_eq!(read(&mut switch, &bus, 8), Err(I2cError::InvalidMessage));
    }

    #[test]
    fn the_switch_is_told_only_when_the_channel_changes() {
        let bus = Bus::default();
        let mut switch = Switch::new(SWITCH, 4);
        switch.init(&bus).unwrap();
        for channel in [2, 2, 2, 1, 1] {
            read(&mut switch, &bus, channel).unwrap();
        }
        assert_eq!(*bus.told.borrow(), [0, 1 << 2, 1 << 1]);
    }

    #[test]
    fn a_switch_that_didnt_hear_is_told_again() {
        let bus = Bus::default();
        let mut switch = Switch::new(SWITCH, 4);
        switch.init(&bus).unwrap();
        *bus.refuse.borrow_mut() = true;
        assert_eq!(read(&mut switch, &bus, 2), Err(I2cError::DataNack));
        *bus.refuse.borrow_mut() = false;
        assert_eq!(read(&mut switch, &bus, 2), Ok(2));
        // One it heard but said it didn't: what it has isn't known, so going back to channel 2 tells it again.
        *bus.garbled.borrow_mut() = true;
        assert_eq!(read(&mut switch, &bus, 1), Err(I2cError::DataNack));
        *bus.garbled.borrow_mut() = false;
        assert_eq!(read(&mut switch, &bus, 2), Ok(2));
    }
}
