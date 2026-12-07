//! verifies: HRM-MPU-008
//! A null pointer read in an interrupt handler is stopped too: on RISC-V a handler runs in machine mode,
//! held to no PMP entry but a locked one, which the null pointer's is.
#![no_std]
#![no_main]

use hermes::irq;

fn handler() {
    // SAFETY: not at all, deliberately. It faults and the image ends.
    unsafe {
        // The boot ROM at 0x1000 on `virt`, inside the region, which there is memory to read: 0 itself is a
        // hole that faults anyway.
        let _ = core::ptr::null::<u8>().add(0x1000).cast::<u32>().read_volatile();
    }
}

hermes::ktest! {
    fn breaks_the_rule() {
        irq::connect(irq::SOFT_LINE, 1, handler).unwrap();
        irq::raise_soft();
        hermes::thread::sleep(10);
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("memprot");
