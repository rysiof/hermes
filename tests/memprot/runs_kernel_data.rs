//! The kernel is stopped from running its own data, and the fault is reported. What it tries
//! to run is an instruction that returns, so nothing but the protection could stop this.
//! verifies: HRM-MPU-008
#![no_std]
#![no_main]

#[repr(align(16))]
struct Data(core::cell::UnsafeCell<[u32; 4]>);
// SAFETY: only this one test thread uses it.
unsafe impl Sync for Data {}

static DATA: Data = Data(core::cell::UnsafeCell::new([0; 4]));

#[cfg(target_arch = "aarch64")]
const RETURN: u32 = 0xd65f_03c0;
// `bx lr`, in Arm state.
#[cfg(target_arch = "arm")]
const RETURN: u32 = 0xe12f_ff1e;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const RETURN: u32 = 0xc3c3_c3c3;
// `ret`, as call0 has it.
#[cfg(target_arch = "xtensa")]
const RETURN: u32 = 0x0000_0080;
// `ret`.
#[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
const RETURN: u32 = 0x0000_8067;

hermes::ktest! {
    fn breaks_the_rule() {
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe {
            DATA.0.get().cast::<u32>().write_volatile(RETURN);
            let jump: fn() = core::mem::transmute(DATA.0.get());
            jump();
        }
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("memprot");
