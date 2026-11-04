//! A fault on purpose, with registers and memory chosen here, so that the core dump it ends in can be
//! held to them. Before faulting it says what the dump has to show, in `HERMES-COREDUMP-EXPECT` lines,
//! which `tools/qemu_runner/coredump_check.py` reads: registers that the fault's own instruction is
//! reached with, the address of that instruction, by its symbol in the image, the stack pointer, a
//! marker on the stack at an address one of those registers holds, and a region given to
//! `coredump::add_region`.

use hermes::println;

const MARKER: [u8; 32] = *b"hermes coredump stack marker 42!";

/// What `add_region` is given. In `.data`, so that it holds this from the start.
static mut REGION: [u8; 16] = *b"region of memory";

/// The values each register gets, by its name in the dump: derived from the name, so a register in
/// the wrong place in a dump has the wrong value for where it's found.
fn value(index: u64) -> u64 {
    0x0123_4567_89ab_cdefu64.rotate_left(index as u32 * 5) ^ index
}

#[cfg(target_arch = "riscv64")]
const REGISTERS: &[(&str, u64)] = &[
    ("s2", 18),
    ("s3", 19),
    ("s4", 20),
    ("s5", 21),
    ("s6", 22),
    ("s7", 23),
    ("s8", 24),
    ("s9", 25),
    ("s10", 26),
    ("s11", 27),
    ("t3", 28),
    ("t4", 29),
    ("a1", 11),
    ("a2", 12),
];
#[cfg(target_arch = "riscv32")]
const REGISTERS: &[(&str, u64)] = &[
    ("s2", 18),
    ("s3", 19),
    ("s4", 20),
    ("s5", 21),
    ("s6", 22),
    ("s7", 23),
    ("s8", 24),
    ("s9", 25),
    ("s10", 26),
    ("s11", 27),
    ("t3", 28),
    ("t4", 29),
    ("a1", 11),
    ("a2", 12),
];
#[cfg(target_arch = "aarch64")]
const REGISTERS: &[(&str, u64)] = &[("x1", 1), ("x2", 2), ("x9", 9), ("x15", 15), ("x16", 16), ("x17", 17)];
#[cfg(target_arch = "arm")]
const REGISTERS: &[(&str, u64)] = &[
    ("r1", 1),
    ("r2", 2),
    ("r3", 3),
    ("r4", 4),
    ("r5", 5),
    ("r8", 8),
    ("r9", 9),
    ("r10", 10),
    ("r11", 11),
    ("r12", 12),
];
#[cfg(target_arch = "x86_64")]
const REGISTERS: &[(&str, u64)] = &[
    ("rbx", 1),
    ("rcx", 2),
    ("rdx", 3),
    ("rsi", 4),
    ("r8", 8),
    ("r9", 9),
    ("r10", 10),
    ("r11", 11),
    ("r12", 12),
    ("r13", 13),
    ("r14", 14),
    ("r15", 15),
];

/// The stack pointer, by its name in the dump.
#[cfg(not(target_arch = "x86_64"))]
const STACK_POINTER: &str = "sp";
#[cfg(target_arch = "x86_64")]
const STACK_POINTER: &str = "rsp";

/// Which register holds the marker's address, by its name in the dump.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
const POINTER: &str = "a0";
#[cfg(target_arch = "aarch64")]
const POINTER: &str = "x0";
#[cfg(target_arch = "arm")]
const POINTER: &str = "r0";
#[cfg(target_arch = "x86_64")]
const POINTER: &str = "rdi";

fn reg(index: u64) -> usize {
    value(index) as usize
}

/// Loads the registers and executes an instruction that isn't one, at `hermes_coredump_fault_here`.
/// It's never inlined, so the symbol is only defined once.
#[inline(never)]
#[allow(named_asm_labels)]
fn fault(marker: *const u8) -> ! {
    // The stack pointer the fault will find, as nothing below moves it.
    let sp: usize;
    // SAFETY: reads the stack pointer, and nothing else.
    unsafe {
        #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
        core::arch::asm!("mv {}, sp", out(reg) sp, options(nomem, nostack));
        #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
        core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack));
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack));
    }
    // Cortex-M's fault comes a word below that, so that the hardware has to align the stack it stacks its
    // frame on, and say so in xPSR, which the dump has to take into account.
    let sp = if cfg!(target_arch = "arm") { sp - 4 } else { sp };
    println!("HERMES-COREDUMP-EXPECT register {}={:#x}", STACK_POINTER, sp);
    hermes::console::drain();
    // SAFETY: never returns: the instruction it ends in is undefined, and the fault is fatal. Every
    // register it sets is an operand, so nothing the compiler had in them is relied on afterwards.
    unsafe {
        #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
        core::arch::asm!(
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "unimp",
            in("a0") marker, in("s2") reg(18), in("s3") reg(19), in("s4") reg(20), in("s5") reg(21),
            in("s6") reg(22), in("s7") reg(23), in("s8") reg(24), in("s9") reg(25), in("s10") reg(26),
            in("s11") reg(27), in("t3") reg(28), in("t4") reg(29), in("a1") reg(11), in("a2") reg(12),
            options(noreturn, nostack),
        );
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!(
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "udf #0",
            in("x0") marker, in("x1") reg(1), in("x2") reg(2), in("x9") reg(9), in("x15") reg(15),
            in("x16") reg(16), in("x17") reg(17),
            options(noreturn, nostack),
        );
        // r7 is the frame pointer in Thumb, so it isn't an operand.
        #[cfg(target_arch = "arm")]
        core::arch::asm!(
            "sub sp, #4",
            ".globl hermes_coredump_fault_here",
            ".thumb_func",
            "hermes_coredump_fault_here:",
            "udf #0",
            in("r0") marker, in("r1") reg(1), in("r2") reg(2), in("r3") reg(3), in("r4") reg(4),
            in("r5") reg(5), in("r8") reg(8), in("r9") reg(9), in("r10") reg(10), in("r11") reg(11),
            in("r12") reg(12), options(noreturn, nostack),
        );
        // rbx can't be an operand, so it's set by hand.
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!(
            "mov rbx, {rbx}",
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "ud2",
            rbx = in(reg) reg(1),
            in("rdi") marker, in("rcx") reg(2), in("rdx") reg(3), in("rsi") reg(4), in("r8") reg(8),
            in("r9") reg(9), in("r10") reg(10), in("r11") reg(11), in("r12") reg(12), in("r13") reg(13),
            in("r14") reg(14), in("r15") reg(15),
            options(noreturn, nostack),
        );
    }
}

fn hex(bytes: &[u8]) -> impl core::fmt::Display + '_ {
    struct Hex<'a>(&'a [u8]);
    impl core::fmt::Display for Hex<'_> {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            self.0.iter().try_for_each(|byte| write!(f, "{:02x}", byte))
        }
    }
    Hex(bytes)
}

pub fn faults() -> ! {
    let width = size_of::<usize>() * 8;
    let mask = if width == 64 { u64::MAX } else { u64::from(u32::MAX) };
    // On this thread's stack, where the dump of the stack has to find it.
    let marker = core::hint::black_box(MARKER);
    let at = &raw const marker as usize;
    let region = &raw const REGION;
    hermes::coredump::add_region(region as usize, size_of::<[u8; 16]>()).unwrap();
    for (name, index) in REGISTERS {
        println!("HERMES-COREDUMP-EXPECT register {}={:#x}", name, value(*index) & mask);
    }
    println!("HERMES-COREDUMP-EXPECT register {}={:#x}", POINTER, at);
    println!("HERMES-COREDUMP-EXPECT pc=hermes_coredump_fault_here");
    println!("HERMES-COREDUMP-EXPECT memory {:#x}={}", at, hex(&marker));
    // SAFETY: only read, and nothing writes it.
    println!(
        "HERMES-COREDUMP-EXPECT memory {:#x}={}",
        region as usize,
        hex(unsafe { &*region })
    );
    println!("HERMES-COREDUMP-EXPECT reason=0");
    // With an FPU, so that a thread that's used it faults with the longer frame that has its registers.
    let _ = core::hint::black_box(core::hint::black_box(1.5f32) * 3.0);
    fault(&raw const marker as *const u8);
}
