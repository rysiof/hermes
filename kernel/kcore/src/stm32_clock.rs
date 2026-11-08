//! The arithmetic of STM32 clock trees, for `drivers/src/soc/stm32.rs`, which checks the devicetree's numbers
//! with it as the image is built: a PLL whose settings are out of the reference manual's ranges, or don't make
//! the rate the devicetree says the system clock is, doesn't build. See docs/DESIGN.md §7.62.

/// The L4's main PLL, as RM0351 §6.2.5 has it: the input divided by M, which must leave 4 to 16 MHz, times N,
/// which must make a VCO of 64 to 344 MHz, divided by R for the system clock, at most 80 MHz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct L4 {
    pub input: u32,
    pub m: u32,
    pub n: u32,
    pub r: u32,
}

impl L4 {
    /// Its PLLCLK, the R output, or None if a setting is one the manual doesn't allow.
    pub const fn output(&self) -> Option<u32> {
        if self.m < 1 || self.m > 8 || self.n < 8 || self.n > 86 {
            return None;
        }
        if !matches!(self.r, 2 | 4 | 6 | 8) {
            return None;
        }
        let vco_input = self.input / self.m;
        if vco_input < 4_000_000 || vco_input > 16_000_000 {
            return None;
        }
        let vco = vco_input as u64 * self.n as u64;
        if vco < 64_000_000 || vco > 344_000_000 {
            return None;
        }
        let output = vco / self.r as u64;
        if output > 80_000_000 {
            return None;
        }
        Some(output as u32)
    }

    /// PLLM, PLLN and PLLR, where PLLCFGR has them. The source, PLLREN and the other outputs are the caller's.
    pub const fn pllcfgr(&self) -> u32 {
        ((self.m - 1) << 4) | (self.n << 8) | ((self.r / 2 - 1) << 25)
    }
}

/// The wait states flash needs for HCLK at `hclk` on an L4 in voltage range 1, which is reset's: RM0351
/// table 12, one for each 16 MHz.
pub const fn l4_flash_wait_states(hclk: u32) -> u32 {
    if hclk == 0 { 0 } else { (hclk - 1) / 16_000_000 }
}

/// Whether `labels` has `label`, so that what a phandle points at can be checked as the image builds.
pub const fn labelled(labels: &[&str], label: &str) -> bool {
    let mut i = 0;
    while i < labels.len() {
        if same(labels[i].as_bytes(), label.as_bytes()) {
            return true;
        }
        i += 1;
    }
    false
}

const fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISCO_L475_IOT1: L4 = L4 { input: 16_000_000, m: 1, n: 20, r: 4 };

    #[test]
    fn the_b_l475e_iot01a_pll_makes_80_mhz() {
        assert_eq!(DISCO_L475_IOT1.output(), Some(80_000_000));
        // PLLM 0, PLLN 20 and PLLR 0b01.
        assert_eq!(DISCO_L475_IOT1.pllcfgr(), (20 << 8) | (1 << 25));
    }

    #[test]
    fn each_field_is_where_rm0351_puts_it() {
        let pll = L4 { input: 16_000_000, m: 4, n: 86, r: 8 };
        assert_eq!(pll.pllcfgr(), (3 << 4) | (86 << 8) | (3 << 25));
        assert_eq!(L4 { r: 2, ..DISCO_L475_IOT1 }.pllcfgr() >> 25, 0);
        assert_eq!(L4 { r: 6, ..DISCO_L475_IOT1 }.pllcfgr() >> 25, 2);
    }

    #[test]
    fn settings_out_of_range_are_refused() {
        // R must be even, from 2 to 8.
        assert_eq!(L4 { r: 3, ..DISCO_L475_IOT1 }.output(), None);
        assert_eq!(L4 { r: 10, ..DISCO_L475_IOT1 }.output(), None);
        // 160 MHz, twice what the chip runs at.
        assert_eq!(L4 { r: 2, ..DISCO_L475_IOT1 }.output(), None);
        // A VCO of 48 MHz, below 64.
        assert_eq!(L4 { n: 12, r: 2, ..DISCO_L475_IOT1 }.output(), None);
        // 32 MHz into the VCO, more than 16.
        assert_eq!(L4 { input: 32_000_000, n: 10, r: 4, ..DISCO_L475_IOT1 }.output(), None);
        // A VCO of 352 MHz, past 344, though 44 MHz out of it would be allowed.
        assert_eq!(L4 { n: 22, r: 8, ..DISCO_L475_IOT1 }.output(), None);
        // 2 MHz into it, less than 4.
        assert_eq!(L4 { m: 8, n: 86, r: 2, ..DISCO_L475_IOT1 }.output(), None);
        assert_eq!(L4 { m: 0, ..DISCO_L475_IOT1 }.output(), None);
        assert_eq!(L4 { n: 87, ..DISCO_L475_IOT1 }.output(), None);
        assert_eq!(L4 { n: 7, ..DISCO_L475_IOT1 }.output(), None);
        // The edges themselves are allowed: a VCO of exactly 64 MHz and 4 MHz into it.
        assert_eq!(L4 { m: 4, n: 16, r: 2, ..DISCO_L475_IOT1 }.output(), Some(32_000_000));
    }

    #[test]
    fn flash_waits_one_state_more_each_16_mhz() {
        assert_eq!(l4_flash_wait_states(4_000_000), 0);
        assert_eq!(l4_flash_wait_states(16_000_000), 0);
        assert_eq!(l4_flash_wait_states(16_000_001), 1);
        assert_eq!(l4_flash_wait_states(48_000_000), 2);
        assert_eq!(l4_flash_wait_states(80_000_000), 4);
    }

    #[test]
    fn labels_are_matched_whole() {
        assert!(labelled(&["clk_hsi"], "clk_hsi"));
        assert!(labelled(&["a", "clk_hsi"], "clk_hsi"));
        assert!(!labelled(&["clk_hsi48"], "clk_hsi"));
        assert!(!labelled(&["clk_hs"], "clk_hsi"));
        assert!(!labelled(&[], "clk_hsi"));
    }
}
