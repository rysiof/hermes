//! What sets a P-state: Zephyr's `cpu_freq_pstate_set`. `set` asks for a frequency, and says what it
//! got, which a PLL's steps make the nearest at or below it.
//!
//! - `CPU_FREQ_PSTATE_SET_STUB`: remembers what it was asked for, and that's all.
//! - `CPU_FREQ_PSTATE_SET_SOC`, on `sifive_u`: the FU540's core PLL, by its PRCI. The CPUs are moved to
//!   the reference clock, the PLL set and waited for until locked, and the CPUs moved back. QEMU keeps the
//!   registers and always says the PLL is locked; its CPUs run at the same speed whatever they say. So this
//!   runs against QEMU's model of the registers, and what it does to the clock is a model.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The clock can't be set to anything at or below this.
    Unreachable,
    /// The PLL didn't lock in time.
    NoLock,
}

#[cfg(CONFIG_CPU_FREQ_PSTATE_SET_STUB)]
mod imp {
    use super::Error;
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

    static SET: AtomicU32 = AtomicU32::new(0);

    pub fn set(frequency_hz: u32) -> Result<u32, Error> {
        SET.store(frequency_hz, SeqCst);
        Ok(frequency_hz)
    }

    pub fn get() -> u32 {
        SET.load(SeqCst)
    }
}

#[cfg(CONFIG_CPU_FREQ_PSTATE_SET_SOC)]
mod imp {
    use super::Error;
    use hermes_dt::labels::prci as node;
    use hermes_kcore::cpu_freq::fu540_pll;

    const COREPLLCFG0: usize = node::REG_ADDR + 0x04;
    const CORECLKSEL: usize = node::REG_ADDR + 0x24;
    const PLL_LOCK: u32 = 1 << 31;
    const DIVR: u32 = 0x3f;
    const DIVF_SHIFT: u32 = 6;
    const DIVF: u32 = 0x1ff;
    const DIVQ_SHIFT: u32 = 15;
    const DIVQ: u32 = 0x7;
    /// One: the CPUs on the reference clock, the oscillator's. Zero: on the core PLL.
    const CORECLKSEL_HFCLK: u32 = 1;
    const LOCK_POLLS: u32 = 100_000;

    fn read(address: usize) -> u32 {
        // SAFETY: a PRCI register, from the devicetree.
        unsafe { (address as *const u32).read_volatile() }
    }

    fn write(address: usize, value: u32) {
        // SAFETY: as `read`. Only this driver writes the core PLL and its mux.
        unsafe { (address as *mut u32).write_volatile(value) }
    }

    pub fn set(frequency_hz: u32) -> Result<u32, Error> {
        let pll = fu540_pll(node::CLOCK_FREQUENCY as u64, frequency_hz.into()).ok_or(Error::Unreachable)?;
        // The CPUs can't run on a PLL that's changing, so they go to the reference while it does.
        write(CORECLKSEL, CORECLKSEL_HFCLK);
        write(COREPLLCFG0, pll.register());
        let mut polls = 0;
        while read(COREPLLCFG0) & PLL_LOCK == 0 {
            polls += 1;
            if polls == LOCK_POLLS {
                // Left on the reference, which is slower, and safe.
                return Err(Error::NoLock);
            }
        }
        write(CORECLKSEL, 0);
        Ok(pll.frequency_hz as u32)
    }

    /// What the PLL is set to, by its registers.
    pub fn get() -> u32 {
        if read(CORECLKSEL) & CORECLKSEL_HFCLK != 0 {
            return node::CLOCK_FREQUENCY;
        }
        let config = read(COREPLLCFG0);
        let (divr, divf, divq) = (config & DIVR, config >> DIVF_SHIFT & DIVF, config >> DIVQ_SHIFT & DIVQ);
        let vco = 2 * (u64::from(node::CLOCK_FREQUENCY) / u64::from(divr + 1)) * u64::from(divf + 1);
        (vco >> divq) as u32
    }
}

pub use imp::{get, set};
