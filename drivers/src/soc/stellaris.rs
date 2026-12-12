//! TI's Stellaris system control, as on the LM3S6965 (its datasheet's chapter 6): each peripheral's clock gated
//! by a bit of RCGC0, RCGC1 or RCGC2, all off from reset but the watchdog's, as Zephyr's `soc_config.c` turns
//! them on for its UARTs and Ethernet controller; and each GPIO pin given to a peripheral by its port's AFSEL,
//! with its digital input on by DEN. QEMU's `stellaris_sys` keeps what RCGC is given and gates nothing, and its
//! GPIO keeps AFSEL and DEN: so none of this is seen to matter there, and it's written as the datasheet says.

const SYSCTL: usize = 0x400f_e000;
const RCGC1: usize = 0x104;
const RCGC2: usize = 0x108;
/// UART0's registers, with UART1 and UART2 after them, and their clocks at RCGC1's bits 0 to 2.
const UART0: usize = 0x4000_c000;
const UART_STRIDE: usize = 0x1000;
/// The Ethernet MAC's and PHY's clocks, in RCGC2.
const RCGC2_EMAC0: u32 = 1 << 28;
const RCGC2_EPHY0: u32 = 1 << 30;
/// Ports A to D, 0x1000 apart, then E to G from here.
const GPIO_A: usize = 0x4000_4000;
const GPIO_E: usize = 0x4002_4000;
const GPIO_AFSEL: usize = 0x420;
const GPIO_DEN: usize = 0x51c;

fn set_bits(address: usize, bits: u32) {
    let register = address as *mut u32;
    // SAFETY: a register of the system control block or a GPIO port, at the datasheet's address, which nothing
    // else is changing now: drivers start one at a time.
    unsafe {
        register.write_volatile(register.read_volatile() | bits);
        // The datasheet asks for a few clocks between gating a peripheral's clock on and using it.
        let _ = register.read_volatile();
    }
}

/// Turns on the clock of the UART whose registers are at `base`.
pub fn uart_clock_enable(base: usize) {
    set_bits(SYSCTL + RCGC1, 1 << ((base - UART0) / UART_STRIDE));
}

/// Turns on the Ethernet controller's clocks, its MAC's and its PHY's.
pub fn ethernet_clock_enable() {
    set_bits(SYSCTL + RCGC2, RCGC2_EMAC0 | RCGC2_EPHY0);
}

/// Gives each pin of `pins`, as a port's number from A as 0 and the pin's, to its alternate function, with the
/// port's clock on first.
pub fn pinmux(pins: &[u32]) {
    for &[port, pin] in pins.as_chunks::<2>().0 {
        set_bits(SYSCTL + RCGC2, 1 << port);
        let base = if port < 4 {
            GPIO_A + port as usize * 0x1000
        } else {
            GPIO_E + (port as usize - 4) * 0x1000
        };
        set_bits(base + GPIO_AFSEL, 1 << pin);
        set_bits(base + GPIO_DEN, 1 << pin);
    }
}
