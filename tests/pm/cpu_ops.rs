//! PM_CPU_OPS: the firmware beneath the kernel answers through the class, by the conduit the devicetree names, and
//! what it refuses comes back as the class's errors. That it starts CPUs, resets and turns off is the SMP, reboot and
//! soft_off tests' to show, on the same boards. See §7.72 of docs/DESIGN.md.
#![no_std]
#![no_main]

use hermes_pm_cpu_ops::Error;

/// Somewhere a CPU could start, which none will, as each call here is refused.
fn nowhere() {}

/// The port's own EL3 code under `virt,secure=on` answers only turning off and resetting.
const ONLY_OFF_AND_RESET: bool = cfg!(CONFIG_ARM64_SECURE_POWER_GPIO);

#[cfg(CONFIG_PM_CPU_OPS_SBI)]
fn sbi_has_what_the_kernel_asks_for() {
    use hermes_pm_cpu_ops::sbi::probe;
    // TIME, IPI, HSM and SRST, by their extension numbers.
    for extension in [0x5449_4d45, 0x0073_5049, 0x0048_534d, 0x5352_5354] {
        assert!(probe(extension), "{extension:#x}");
    }
    assert!(!probe(0x0123_4567));
}

/// PSCI has nothing to probe that the other cases don't show.
#[cfg(not(CONFIG_PM_CPU_OPS_SBI))]
fn sbi_has_what_the_kernel_asks_for() {}

hermes::ktest! {
    fn the_firmware_says_which_version_it_is() {
        let version = hermes_pm_cpu_ops::version();
        if ONLY_OFF_AND_RESET {
            // PSCI's NOT_SUPPORTED, as the EL3 code has nothing else to say.
            assert_eq!(version, u32::MAX);
        } else if cfg!(CONFIG_PM_CPU_OPS_PSCI) {
            // 0.2 at least, which is where CPU_ON's function numbers and SYSTEM_RESET come from.
            assert!(version != u32::MAX && (version >> 16 > 0 || version & 0xffff >= 2), "PSCI {version:#x}");
        } else {
            // SBI 0.3 at least, for SRST; OpenSBI 1.5 says 2.0.
            assert!(version >= 3 && version >> 31 == 0, "SBI {version:#x}");
        }
    }

    // CPU 0 is running this.
    fn starting_a_cpu_thats_on_is_refused() {
        let expected = if ONLY_OFF_AND_RESET { Error::NotSupported } else { Error::AlreadyOn };
        // SAFETY: CPU 0 is running, so the firmware refuses, and nothing starts at `nowhere`.
        assert_eq!(unsafe { hermes_pm_cpu_ops::cpu_on(0, nowhere as *const () as usize, 0) }, Err(expected));
    }

    fn starting_a_cpu_that_isnt_there_is_refused() {
        let expected = if ONLY_OFF_AND_RESET { Error::NotSupported } else { Error::InvalidParameters };
        // SAFETY: there's no CPU 64, so the firmware refuses, and nothing starts at `nowhere`.
        assert_eq!(unsafe { hermes_pm_cpu_ops::cpu_on(64, nowhere as *const () as usize, 0) }, Err(expected));
    }

    fn the_firmware_has_what_the_kernel_asks_for() {
        sbi_has_what_the_kernel_asks_for();
    }
}

hermes::ktest_main!("cpu_ops");
