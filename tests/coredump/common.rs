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
const fn value(index: u64) -> u64 {
    0x0123_4567_89ab_cdefu64.rotate_left(index as u32 * 5) ^ index
}

/// The same, as a 32-bit register has it.
#[allow(dead_code)]
const fn value32(index: u64) -> u32 {
    value(index) as u32
}

#[cfg(any(target_arch = "riscv64", all(target_arch = "riscv32", not(CONFIG_RISCV_ISA_RV32E))))]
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
// RV32E has x0 to x15, and the rest of Zephyr's block is zero: that's held to as well.
#[cfg(all(target_arch = "riscv32", CONFIG_RISCV_ISA_RV32E))]
const REGISTERS: &[(&str, u64)] = &[
    ("t0", 5),
    ("t1", 6),
    ("t2", 7),
    ("s1", 9),
    ("a1", 11),
    ("a2", 12),
    ("a3", 13),
    ("a4", 14),
    ("a5", 15),
];
#[cfg(all(target_arch = "riscv32", CONFIG_RISCV_ISA_RV32E))]
const ZEROES: &[&str] = &["a6", "a7", "s2", "s11", "t3", "t6"];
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
#[cfg(target_arch = "x86")]
const REGISTERS: &[(&str, u64)] = &[("eax", 0), ("ecx", 1), ("edx", 2), ("ebx", 3), ("ebp", 5), ("esi", 6)];
// a3 to a15, as `hermes_xtensa_probe_coredump_fault` loads them: a4 to a15, then a3.
#[cfg(target_arch = "xtensa")]
const REGISTERS: &[(&str, u64)] = &[
    ("a4", 4),
    ("a5", 5),
    ("a6", 6),
    ("a7", 7),
    ("a8", 8),
    ("a9", 9),
    ("a10", 10),
    ("a11", 11),
    ("a12", 12),
    ("a13", 13),
    ("a14", 14),
    ("a15", 15),
    ("a3", 3),
];

#[cfg(not(all(target_arch = "riscv32", CONFIG_RISCV_ISA_RV32E)))]
const ZEROES: &[&str] = &[];

/// The stack pointer, by its name in the dump.
#[cfg(not(any(target_arch = "x86_64", target_arch = "x86", target_arch = "xtensa")))]
const STACK_POINTER: &str = "sp";
#[cfg(target_arch = "x86_64")]
const STACK_POINTER: &str = "rsp";
#[cfg(target_arch = "x86")]
const STACK_POINTER: &str = "esp";
#[cfg(target_arch = "xtensa")]
const STACK_POINTER: &str = "a1";

/// Which register holds the marker's address, by its name in the dump.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
const POINTER: &str = "a0";
#[cfg(target_arch = "aarch64")]
const POINTER: &str = "x0";
#[cfg(target_arch = "arm")]
const POINTER: &str = "r0";
#[cfg(target_arch = "x86_64")]
const POINTER: &str = "rdi";
#[cfg(target_arch = "x86")]
const POINTER: &str = "edi";
#[cfg(target_arch = "xtensa")]
const POINTER: &str = "a2";

#[allow(dead_code)]
fn reg(index: u64) -> usize {
    value(index) as usize
}

/// What Armv6-M's fault loads into r8 to r12 and then r1 to r5, as Thumb-1 can't take the high ones as
/// operands.
#[cfg(CONFIG_ARMV6_M_ARMV8_M_BASELINE)]
static V6M_VALUES: [u32; 10] =
    [value32(8), value32(9), value32(10), value32(11), value32(12), value32(1), value32(2), value32(3), value32(4), value32(5)];

/// What Xtensa's fault loads into a4 to a15 and then a3.
#[cfg(target_arch = "xtensa")]
static XTENSA_VALUES: [u32; 13] = [
    value32(4),
    value32(5),
    value32(6),
    value32(7),
    value32(8),
    value32(9),
    value32(10),
    value32(11),
    value32(12),
    value32(13),
    value32(14),
    value32(15),
    value32(3),
];

#[cfg(target_arch = "xtensa")]
unsafe extern "C" {
    /// Stable Rust has no `asm!` for Xtensa, so its port has these, in `port.s`.
    fn hermes_xtensa_probe_sp() -> usize;
    fn hermes_xtensa_probe_coredump_fault(marker: *const u8, values: *const u32) -> !;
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
        #[cfg(target_arch = "x86")]
        core::arch::asm!("mov {}, esp", out(reg) sp, options(nomem, nostack));
        // Its caller's, which is this function's, as call0 doesn't move it.
        #[cfg(target_arch = "xtensa")]
        {
            sp = hermes_xtensa_probe_sp();
        }
    }
    // Cortex-M's fault comes a word below that, so that the hardware has to align the stack it stacks its
    // frame on, and say so in xPSR, which the dump has to take into account.
    let sp = if cfg!(target_arch = "arm") { sp - 4 } else { sp };
    println!("HERMES-COREDUMP-EXPECT register {}={:#x}", STACK_POINTER, sp);
    hermes::console::drain();
    // SAFETY: never returns: the instruction it ends in is undefined, and the fault is fatal. Every
    // register it sets is an operand, so nothing the compiler had in them is relied on afterwards.
    unsafe {
        #[cfg(any(target_arch = "riscv64", all(target_arch = "riscv32", not(CONFIG_RISCV_ISA_RV32E))))]
        core::arch::asm!(
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "unimp",
            in("a0") marker, in("s2") reg(18), in("s3") reg(19), in("s4") reg(20), in("s5") reg(21),
            in("s6") reg(22), in("s7") reg(23), in("s8") reg(24), in("s9") reg(25), in("s10") reg(26),
            in("s11") reg(27), in("t3") reg(28), in("t4") reg(29), in("a1") reg(11), in("a2") reg(12),
            options(noreturn, nostack),
        );
        // s1 can't be an operand, so it's set by hand.
        #[cfg(all(target_arch = "riscv32", CONFIG_RISCV_ISA_RV32E))]
        core::arch::asm!(
            "li s1, {s1}",
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "unimp",
            s1 = const value32(9),
            in("a0") marker, in("t0") reg(5), in("t1") reg(6), in("t2") reg(7), in("a1") reg(11),
            in("a2") reg(12), in("a3") reg(13), in("a4") reg(14), in("a5") reg(15),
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
        #[cfg(all(target_arch = "arm", not(CONFIG_ARMV6_M_ARMV8_M_BASELINE)))]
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
        // Thumb-1 takes no high register as an operand, and moves to one only from another register:
        // r8 to r12 are loaded by way of r2, then r2 to r5, and last r1, from what r1 points at.
        #[cfg(CONFIG_ARMV6_M_ARMV8_M_BASELINE)]
        core::arch::asm!(
            "ldr r2, [r1, #0]",
            "mov r8, r2",
            "ldr r2, [r1, #4]",
            "mov r9, r2",
            "ldr r2, [r1, #8]",
            "mov r10, r2",
            "ldr r2, [r1, #12]",
            "mov r11, r2",
            "ldr r2, [r1, #16]",
            "mov r12, r2",
            "ldr r2, [r1, #24]",
            "ldr r3, [r1, #28]",
            "ldr r4, [r1, #32]",
            "ldr r5, [r1, #36]",
            "ldr r1, [r1, #20]",
            "sub sp, #4",
            ".globl hermes_coredump_fault_here",
            ".thumb_func",
            "hermes_coredump_fault_here:",
            "udf #0",
            in("r0") marker, in("r1") &raw const V6M_VALUES,
            options(noreturn, nostack),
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
        // esi and ebp can't be operands, so they're set by hand.
        #[cfg(target_arch = "x86")]
        core::arch::asm!(
            "mov esi, {esi}",
            "mov ebp, {ebp}",
            ".globl hermes_coredump_fault_here",
            "hermes_coredump_fault_here:",
            "ud2",
            esi = const value32(6),
            ebp = const value32(5),
            in("edi") marker, in("eax") reg(0), in("ecx") reg(1), in("edx") reg(2), in("ebx") reg(3),
            options(noreturn, nostack),
        );
        #[cfg(target_arch = "xtensa")]
        hermes_xtensa_probe_coredump_fault(marker, XTENSA_VALUES.as_ptr());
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
    for name in ZEROES {
        println!("HERMES-COREDUMP-EXPECT register {}=0x0", name);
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
