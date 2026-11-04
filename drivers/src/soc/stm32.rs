//! STM32's reset and clock control and its GPIO's alternate functions, which every peripheral needs set before
//! it does anything: a peripheral that isn't clocked reads as zero and ignores writes, and one whose pins are
//! still inputs sends nothing anywhere. Zephyr does these by `clock_control_on` and `pinctrl`; here they're
//! only what a driver asks for as it starts, from its node's `clock-gate` and `pinmux`.
//!
//! RCC is `labels::rcc`, and the GPIO ports follow each other every 0x400 bytes from `labels::pinctrl`, as on
//! the F2, F4 and F7, whose own clocks are a bit each, by port, in the register its `clock-gate` names.

use hermes_dt::labels::{pinctrl, rcc};

const PORT_STRIDE: usize = 0x400;
const MODER: usize = 0x00;
const AFRL: usize = 0x20;
const MODE_ALTERNATE: u32 = 0b10;

fn modify(address: usize, clear: u32, set: u32) {
    let register = address as *mut u32;
    // SAFETY: a register of RCC or a GPIO port, from the devicetree, which nothing else is changing now: these
    // run as the drivers that need them start, one at a time.
    unsafe { register.write_volatile(register.read_volatile() & !clear | set) };
}

/// Turns on the clocks `mask` has in the RCC register at `offset`. The manual has two cycles pass before the
/// peripheral can be used, which reading the register back takes.
pub fn clock_enable(offset: u32, mask: u32) {
    let register = rcc::REG_ADDR + offset as usize;
    modify(register, 0, mask);
    // SAFETY: as in `modify`; the read only waits.
    let _ = unsafe { (register as *const u32).read_volatile() };
}

/// The word at bit `shift` of `fields`, `width` bits wide, as `value` instead.
pub const fn field(fields: u32, shift: u32, width: u32, value: u32) -> u32 {
    let mask = ((1 << width) - 1) << shift;
    fields & !mask | (value << shift) & mask
}

/// Gives each pin of `pins`, as port, pin and alternate function, three numbers each, to that function. Port
/// A is 0. Each port's clock is turned on first.
pub fn pinmux(pins: &[u32]) {
    for &[port, number, function] in pins.as_chunks::<3>().0 {
        clock_enable(pinctrl::CLOCK_GATE, 1 << port);
        let base = pinctrl::REG_ADDR + port as usize * PORT_STRIDE;
        let afr = base + AFRL + (number as usize / 8) * 4;
        // SAFETY: as in `modify`.
        unsafe {
            let afr = afr as *mut u32;
            afr.write_volatile(field(afr.read_volatile(), (number % 8) * 4, 4, function));
            let moder = (base + MODER) as *mut u32;
            moder.write_volatile(field(moder.read_volatile(), number * 2, 2, MODE_ALTERNATE));
        }
    }
}
