//! A Lakemont is a Pentium's instruction set: no CMOV, which came with the Pentium Pro. What Rust's
//! i586 target compiles has none, and this holds QEMU to refusing it, as without that the board would
//! show nothing qemu_x86 doesn't. On qemu_x86, whose qemu32 is a Pentium Pro, the same CMOV runs.
#![no_std]
#![no_main]

use core::arch::asm;

hermes::ktest! {
    fn cmov_is_a_pentium_pros() {
        let (mut chosen, other) = (1u32, 2u32);
        // SAFETY: a register move, if the CPU has the instruction; if not, the CPU's #UD, vector 6.
        unsafe {
            asm!(
                "xor {scratch}, {scratch}",
                "cmovz {chosen}, {other}",
                scratch = out(reg) _,
                chosen = inout(reg) chosen,
                other = in(reg) other,
                options(nomem, nostack),
            )
        };
        assert_eq!(chosen, 2);
    }
}

hermes::ktest_main!("i586");
