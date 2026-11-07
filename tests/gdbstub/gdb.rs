//! A host GDB debugs this image through the stub, on the board's second UART: `gdb_peer.py` drives it.
//! The image stops at boot for GDB, which sets a breakpoint on `gdbstub_target` and continues to it,
//! reads the PC and the argument, by a register or the stack, reads `GDBSTUB_VALUE` and writes it,
//! steps an instruction, and continues. The image then has to see what GDB wrote.
#![no_std]
#![no_main]

/// What the image starts with, which GDB reads.
const BEFORE: u32 = 0x1234_5678;
/// What GDB writes.
const WRITTEN: u32 = 0xfeed_f00d;
/// What GDB finds as the argument at the breakpoint.
const ARGUMENT: u32 = 0xc0de_0042;

#[unsafe(no_mangle)]
static mut GDBSTUB_VALUE: u32 = BEFORE;

/// Where GDB's breakpoint goes.
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gdbstub_target(argument: u32) -> u32 {
    core::hint::black_box(argument).wrapping_mul(3)
}

hermes::ktest! {
    fn gdb_stops_reads_writes_and_steps() {
        let result = gdbstub_target(core::hint::black_box(ARGUMENT));
        assert_eq!(result, ARGUMENT.wrapping_mul(3), "the step changed what the function did");
        // SAFETY: a plain word, which only GDB writes, while this is stopped.
        let value = unsafe { (&raw const GDBSTUB_VALUE).read_volatile() };
        hermes::println!("gdbstub: value {:#010x}", value);
        assert_eq!(value, WRITTEN, "GDB's write didn't reach the image");
    }
}

hermes::ktest_main!("gdbstub");
