//! What boot leaves caches as, in an image of its own, as anything in another test that turns them off and on
//! again would hide it. On QEMU's M7 and M55, CCR ignores the bits, so those read off.
#![no_std]
#![no_main]

use hermes::cache;

include!("enable_bits.rs");

hermes::ktest! {
    fn caches_are_as_boot_should_have_left_them() {
        let on = if cfg!(any(CONFIG_CPU_CORTEX_M7, CONFIG_CPU_CORTEX_M55)) {
            Some(false)
        } else if cfg!(any(target_arch = "aarch64", CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R, target_arch = "x86_64")) {
            Some(true)
        } else {
            None
        };
        assert_eq!(cache::data_is_enabled(), on);
        assert_eq!(cache::instr_is_enabled(), on);
        assert_eq!(data_enable_bit(), on);
        assert_eq!(instr_enable_bit(), on);
    }
}

hermes::ktest_main!("cache_boot");
