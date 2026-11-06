//! `CONFIG_DCACHE=n` and `CONFIG_ICACHE=n`: maintenance does nothing, and boot leaves them off, where a
//! CPU has a say on that and QEMU's model of it shows one. Only the M profile's enable bits don't.
#![no_std]
#![no_main]

use hermes::cache;

static BUFFER: [u8; 256] = [0; 256];

hermes::ktest! {
    fn it_really_is_configured_off() {
        assert!(!cfg!(CONFIG_DCACHE));
        assert!(!cfg!(CONFIG_ICACHE));
    }

    fn maintenance_has_nothing_to_walk() {
        assert_eq!(cache::data_line_size(), 0);
        assert_eq!(cache::instr_line_size(), 0);
        assert_eq!(cache::data_geometry(0), None);
        assert_eq!(cache::instr_geometry(), None);
    }

    fn boot_left_them_off() {
        let data = cache::data_is_enabled();
        let instructions = cache::instr_is_enabled();
        #[cfg(any(target_arch = "aarch64", CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R, CONFIG_CPU_CORTEX_M7, CONFIG_CPU_CORTEX_M55))]
        assert_eq!((data, instructions), (Some(false), Some(false)));
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        assert_eq!((data, instructions), (Some(false), Some(false)));
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        assert_eq!((data, instructions), (None, None));
        let _ = (data, instructions);
    }

    fn the_api_does_nothing_and_says_so() {
        cache::data_enable();
        cache::instr_enable();
        #[cfg(any(target_arch = "aarch64", CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R))]
        assert_eq!((cache::data_is_enabled(), cache::instr_is_enabled()), (Some(false), Some(false)));
        cache::data_flush_all();
        cache::data_invalidate_all();
        cache::data_flush_range(BUFFER.as_ptr(), BUFFER.len());
        assert!(!cache::dma_needs_maintenance());
        assert_eq!(cache::dma_sync_for_device(BUFFER.as_ptr(), 3, cache::DmaDirection::FromDevice), Ok(()));
    }
}

hermes::ktest_main!("cache_off");
