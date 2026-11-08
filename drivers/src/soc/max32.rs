//! Analog Devices MAX32's global control registers, GCR, whose PCLKDIS registers gate each peripheral's clock: a
//! bit set is a clock off, and all are off from reset. Zephyr's `clock_control_max32` turns one on as a driver
//! asks; here a driver asks as it starts, from its node's `clock-gate`, the offset in GCR of the register and the
//! bit's number. The system clock is left as reset leaves it, on the 60 MHz ISO.

use hermes_dt::labels::{gcr, pinctrl};

/// Turns on the clock of bit `bit` of the PCLKDIS register at `offset`, by clearing it.
pub fn clock_enable(offset: u32, bit: u32) {
    let register = (gcr::REG_ADDR + offset as usize) as *mut u32;
    // SAFETY: a register of GCR, from the devicetree, which nothing else is changing now: drivers start one at a
    // time.
    unsafe { register.write_volatile(register.read_volatile() & !(1 << bit)) };
}

/// GPIO0 and GPIO1, 0x1000 apart from `labels::pinctrl`. GPIO2, elsewhere, isn't reached.
const PORT_STRIDE: usize = 0x1000;
const EN0_CLR: usize = 0x08;
const EN1_SET: usize = 0x6c;
const EN1_CLR: usize = 0x70;
const EN2_CLR: usize = 0x7c;
/// PCLKDIS0's bit for GPIO0, GPIO1 after it.
const GPIO0_GATE: u32 = 0;
const PCLKDIS0: u32 = 0x24;

/// Gives each pin of `pins`, as port, pin and alternate function, three numbers each, to that function: 1 or 2.
/// A pin's function is three bits across EN0, EN1 and EN2, all clear for AF1 and EN1 alone for AF2, as the
/// MAX78000 user guide's GPIO chapter has them; each register has a SET and a CLR beside it, so one pin changes
/// alone. Each port's clock is turned on first.
pub fn pinmux(pins: &[u32]) {
    for &[port, number, function] in pins.as_chunks::<3>().0 {
        clock_enable(PCLKDIS0, GPIO0_GATE + port);
        let base = pinctrl::REG_ADDR + port as usize * PORT_STRIDE;
        let mask = 1u32 << number;
        let write = |offset: usize| {
            // SAFETY: a SET or CLR register of a GPIO port, from the devicetree, which only change the bits written.
            unsafe { ((base + offset) as *mut u32).write_volatile(mask) }
        };
        write(EN0_CLR);
        write(EN2_CLR);
        write(if function == 2 { EN1_SET } else { EN1_CLR });
    }
}
