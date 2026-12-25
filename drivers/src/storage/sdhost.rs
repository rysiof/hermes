//! Broadcom's BCM2835 SDHost, as Zephyr's `sdhc_bcm2835_sdhost`. What it's told is
//! `hermes_kcore::storage::sdhost`'s; what's here opens its registers, and first has the GPIO block route
//! pins 48 to 53 to it, by their alternate function 0, which is what has the card on it rather than on the
//! SoC's SDHCI. Zephyr does that by pinctrl, which there is no class for here.

use crate::bus::Mmio;
use hermes_dt::labels::sdhost as node;
use hermes_kcore::regs::Regs;
use hermes_kcore::storage::sdhost::Sdhost;

/// GPFSEL4 has pins 40 to 49 and GPFSEL5 50 to 59, three bits each.
const GPFSEL4: usize = 0x10;
const GPFSEL5: usize = 0x14;
const ALT0: u32 = 0b100;
const FIRST_PIN: u32 = 48;
const LAST_PIN: u32 = 53;

fn route_pins(gpio: usize) {
    let mut regs = Mmio(gpio);
    for register in [GPFSEL4, GPFSEL5] {
        let first = (register as u32 - GPFSEL4 as u32) / 4 * 10 + 40;
        let mut value = regs.read(register);
        for pin in FIRST_PIN.max(first)..=LAST_PIN.min(first + 9) {
            let shift = 3 * (pin - first);
            value = value & !(0b111 << shift) | ALT0 << shift;
        }
        regs.write(register, value);
    }
}

/// The controller, with its card routed to it.
pub fn open() -> Sdhost<Mmio> {
    if node::HERMES_GPIO_FSEL != 0 {
        route_pins(node::HERMES_GPIO_FSEL as usize);
    }
    Sdhost::new(Mmio(node::REG_ADDR), node::CLOCK_FREQUENCY)
}
