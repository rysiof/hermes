//! Whether accessed and dirty bits come from the hardware or from faults, each CPU does as it says.
#![no_std]
#![no_main]

include!("paging_common.rs");

use hermes::mm::paging::{self, page_in, page_out};
use hermes::mm::{self, MapFlags};

/// Whether a write to a clean page in memory faults, for software to note it, on this hardware.
fn writes_fault() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        false
    }
    #[cfg(target_arch = "arm")]
    {
        true
    }
    #[cfg(target_arch = "aarch64")]
    {
        let features: u64;
        // SAFETY: reads an ID register.
        unsafe { core::arch::asm!("mrs {}, id_aa64mmfr1_el1", out(reg) features, options(nomem, nostack)) };
        features & 0xf < 2
    }
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    {
        // QEMU sets them itself, unless it's been told to do as the Svade extension says, as the
        // image knows by what's written here by its test.
        hermes_config::MM_USER_VIRT_PAGES == 17
    }
    // The MMU notes neither, so a clean page is mapped read-only until it's written.
    #[cfg(target_arch = "xtensa")]
    {
        true
    }
}

hermes::ktest! {
    fn a_write_is_noted_the_way_the_hardware_does_it() {
        paging::set_store(ram_store(8));
        let memory = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        fill(memory, 1, 1);
        page_out(memory, PAGE).unwrap();
        page_in(memory, PAGE).unwrap();
        let before = paging::stats();
        // SAFETY: mapped.
        unsafe { memory.write_volatile(9) };
        let faults = paging::stats().soft_faults - before.soft_faults;
        assert_eq!(faults, u64::from(writes_fault()), "{:?}", paging::stats());
        // However it was found out, it was: this write goes to the store.
        let writes = WRITES.load(SeqCst);
        page_out(memory, PAGE).unwrap();
        assert_eq!(WRITES.load(SeqCst), writes + 1);
        // SAFETY: mapped.
        assert_eq!(unsafe { memory.read_volatile() }, 9);
    }
}

hermes::ktest_main!("tracking");
