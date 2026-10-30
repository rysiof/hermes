//! The kernel is stopped from doing this, and the fault is reported.
#![no_std]
#![no_main]

#[allow(dead_code)]
static CONSTANT: u32 = 0x55aa_55aa;
#[allow(dead_code)]
static mut DATA: [u32; 16] = [0; 16];

fn probe() {}

hermes::ktest! {
    fn breaks_the_rule() {
        let _ = probe;
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe {
            let jump: fn() = core::mem::transmute(&raw const DATA); jump();
        }
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("memprot");
