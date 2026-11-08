//! STM32's reset and clock control and its GPIO's alternate functions, which every peripheral needs set before
//! it does anything: a peripheral that isn't clocked reads as zero and ignores writes, and one whose pins are
//! still inputs sends nothing anywhere. Zephyr does these by `clock_control_on` and `pinctrl`; here they're
//! only what a driver asks for as it starts, from its node's `clock-gate` and `pinmux`.
//!
//! RCC is `labels::rcc`, and the GPIO ports follow each other every 0x400 bytes from `labels::pinctrl`, whose own
//! clocks are a bit each, by port, in the register its `clock-gate` names: from bit 0 on the F2, F4 and L4, and
//! from bit 2 on the F1. The F1's ports are another design, with no alternate function numbers: see `pinmux`.
//!
//! On the L4 the system clock can also be moved onto the PLL, as the devicetree says, before anything else
//! starts: `early_init`.

use hermes_dt::labels::{pinctrl, rcc};

const PORT_STRIDE: usize = 0x400;
#[cfg(not(CONFIG_SOC_SERIES_STM32F1X))]
const MODER: usize = 0x00;
#[cfg(not(CONFIG_SOC_SERIES_STM32F1X))]
const AFRL: usize = 0x20;
#[cfg(not(CONFIG_SOC_SERIES_STM32F1X))]
const MODE_ALTERNATE: u32 = 0b10;
/// The bit of port A's clock in its enable register.
#[cfg(CONFIG_SOC_SERIES_STM32F1X)]
const FIRST_PORT_GATE: u32 = 2;
#[cfg(not(CONFIG_SOC_SERIES_STM32F1X))]
const FIRST_PORT_GATE: u32 = 0;
/// The F1's CRL, and CRH after it: four bits a pin, MODE and then CNF.
#[cfg(CONFIG_SOC_SERIES_STM32F1X)]
const CRL: usize = 0x00;
/// An output at up to 50 MHz, driven by its peripheral, push-pull: MODE 0b11 and CNF 0b10.
#[cfg(CONFIG_SOC_SERIES_STM32F1X)]
const F1_ALTERNATE_PUSH_PULL: u32 = 0b1011;
/// An input left floating, as reset leaves every pin: MODE 0b00 and CNF 0b01.
#[cfg(CONFIG_SOC_SERIES_STM32F1X)]
const F1_INPUT_FLOATING: u32 = 0b0100;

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
#[cfg(not(CONFIG_SOC_SERIES_STM32F1X))]
pub fn pinmux(pins: &[u32]) {
    for &[port, number, function] in pins.as_chunks::<3>().0 {
        clock_enable(pinctrl::CLOCK_GATE, 1 << (port + FIRST_PORT_GATE));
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

/// The F1's: a pin goes to its peripheral by being an output the peripheral drives, or an input it reads, and
/// which peripheral is fixed, unless AFIO remaps it, which nothing here does. So the third number of each is 1
/// for an output, such as a TX, and 0 for an input, such as an RX, which is what Zephyr's F1 pinctrl's
/// `STM32F1_PINMUX` says by ALTERNATE and INPUT.
#[cfg(CONFIG_SOC_SERIES_STM32F1X)]
pub fn pinmux(pins: &[u32]) {
    for &[port, number, output] in pins.as_chunks::<3>().0 {
        clock_enable(pinctrl::CLOCK_GATE, 1 << (port + FIRST_PORT_GATE));
        let config = if output != 0 {
            F1_ALTERNATE_PUSH_PULL
        } else {
            F1_INPUT_FLOATING
        };
        let register = pinctrl::REG_ADDR + port as usize * PORT_STRIDE + CRL + (number as usize / 8) * 4;
        // SAFETY: as in `modify`.
        unsafe {
            let register = register as *mut u32;
            register.write_volatile(field(register.read_volatile(), (number % 8) * 4, 4, config));
        }
    }
}

/// What has to happen before any peripheral starts: the clocks, where the devicetree moves them off reset's.
pub fn early_init() {
    #[cfg(CONFIG_CLOCK_STM32_SYSCLK_PLL)]
    l4_clocks::init();
}

/// The L4's system clock onto its main PLL, as RM0351 §6.2 has it, from the `st,stm32l4-pll-clock` node, at the
/// rate `rcc`'s `clock-frequency` says, with AHB, APB1 and APB2 undivided: Zephyr's `clock_control_stm32_ll`
/// for the L4. The PLL's source is the 16 MHz HSI, which is what the B-L475E-IOT01A uses.
#[cfg(CONFIG_CLOCK_STM32_SYSCLK_PLL)]
mod l4_clocks {
    use super::modify;
    use hermes_dt::labels::{flash_controller, pll, rcc};
    use hermes_kcore::stm32_clock;

    const CR: usize = 0x00;
    const CFGR: usize = 0x08;
    const PLLCFGR: usize = 0x0c;
    const CR_HSION: u32 = 1 << 8;
    const CR_HSIRDY: u32 = 1 << 10;
    const CR_PLLON: u32 = 1 << 24;
    const CR_PLLRDY: u32 = 1 << 25;
    const PLLCFGR_SRC_HSI: u32 = 0b10;
    const PLLCFGR_PLLREN: u32 = 1 << 24;
    const CFGR_SW_PLL: u32 = 0b11;
    /// SW, HPRE, PPRE1 and PPRE2: zero is the HSI-or-MSI and no division.
    const CFGR_SW_PRESCALERS: u32 = 0x3ff3;
    /// FLASH's ACR, whose low bits are its wait states.
    const ACR: usize = 0x00;

    const PLL: stm32_clock::L4 = stm32_clock::L4 {
        input: pll::CLOCKS::CLOCK_FREQUENCY,
        m: pll::DIV_M,
        n: pll::MUL_N,
        r: pll::DIV_R,
    };
    const _: () = assert!(
        matches!(PLL.output(), Some(rate) if rate == rcc::CLOCK_FREQUENCY),
        "the PLL's settings don't make rcc's clock-frequency"
    );
    const _: () = assert!(
        stm32_clock::labelled(pll::CLOCKS::LABELS, "clk_hsi"),
        "only the HSI is a source of the L4's PLL here"
    );

    fn read(offset: usize) -> u32 {
        // SAFETY: a register of RCC, from the devicetree.
        unsafe { ((rcc::REG_ADDR + offset) as *const u32).read_volatile() }
    }

    pub fn init() {
        modify(rcc::REG_ADDR + CR, 0, CR_HSION);
        while read(CR) & CR_HSIRDY == 0 {}
        // Flash slows before the clock speeds up, so it's never read too fast.
        modify(
            flash_controller::REG_ADDR + ACR,
            0b111,
            stm32_clock::l4_flash_wait_states(rcc::CLOCK_FREQUENCY),
        );
        // The PLL can only be set up while it's off, which it is from reset, unless a bootloader left it on.
        modify(rcc::REG_ADDR + CR, CR_PLLON, 0);
        while read(CR) & CR_PLLRDY != 0 {}
        let config = PLLCFGR_SRC_HSI | PLL.pllcfgr() | PLLCFGR_PLLREN;
        modify(rcc::REG_ADDR + PLLCFGR, !0, config);
        modify(rcc::REG_ADDR + CR, 0, CR_PLLON);
        while read(CR) & CR_PLLRDY == 0 {}
        // HPRE, PPRE1 and PPRE2 all undivided, and SYSCLK from the PLL, which SWS says once it's so.
        modify(rcc::REG_ADDR + CFGR, CFGR_SW_PRESCALERS, CFGR_SW_PLL);
        while (read(CFGR) >> 2) & 0b11 != CFGR_SW_PLL {}
    }
}
