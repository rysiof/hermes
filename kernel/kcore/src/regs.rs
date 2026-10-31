//! A device's registers, as the logic that drives it sees them. Keeping the logic to this means it
//! runs on the host against a model of the device, and a driver is only what opens the real ones.

pub trait Regs {
    fn read(&mut self, offset: usize) -> u32;
    fn write(&mut self, offset: usize, value: u32);
}
