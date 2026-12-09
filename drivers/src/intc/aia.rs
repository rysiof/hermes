//! RISC-V's Advanced Interrupt Architecture in machine mode, for the external lines in the PLIC's place: the
//! machine-level APLIC, in MSI delivery mode, turns each wired line into a message to the first hart's
//! machine-level IMSIC, as the identity of the line's own number, and a PCIe device's MSI or MSI-X is written
//! to that interrupt file directly. Zephyr's `RISCV_APLIC_MSI` and `RISCV_IMSIC`. The software and timer
//! interrupts stay the CLINT's, in [`super::plic`], which calls this for the rest. See §7.72 of the design.
//!
//! An identity's number is its priority in an IMSIC, the lowest first, so the kernel's priorities aren't
//! kept, and there's no nesting.
//!
//! Identities: a wired line's is its own number, 1 to `SOURCES`; a message's for line `n` is
//! [`MSI_BASE`]` + n`, past the numbers the kernel has for the timer and the IPI. Nothing else is enabled in
//! the file, and a claim of an identity whose line the kernel hasn't enabled is spurious.

use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};
use hermes_dt::labels::{aplic, imsic};

const APLIC: usize = aplic::REG_ADDR;
pub const SOURCES: u32 = aplic::RISCV_NUM_SOURCES;
/// Not the hardware's: only what the local lines' levels are counted against.
pub const MAX_PRIORITY: u32 = 7;

const DOMAINCFG: usize = APLIC;
const DOMAINCFG_IE: u32 = 1 << 8;
const DOMAINCFG_DM_MSI: u32 = 1 << 2;
const MSIADDRCFG: usize = APLIC + 0x1bc0;
const MSIADDRCFGH: usize = APLIC + 0x1bc4;
const SETIPNUM: usize = APLIC + 0x1cdc;
const SETIENUM: usize = APLIC + 0x1edc;
const CLRIENUM: usize = APLIC + 0x1fdc;
/// A source that's asserted for as long as its input is high: every device on QEMU's `virt`.
const SM_LEVEL_HIGH: u32 = 6;
const TARGET_HART_SHIFT: u32 = 18;

/// The first hart's interrupt file, where every line is sent, as the PLIC's lines stay with it too. A
/// message's data written here is the identity made pending.
pub const FILE: usize = imsic::REG_ADDR;
/// Each hart's file a page after the last, so a hart's index is the low bits of the page number.
const HART_INDEX_WIDTH: u32 = usize::BITS - (hermes_config::MP_MAX_NUM_CPUS as usize - 1).leading_zeros();
/// The one the lines go to.
const HART: u32 = 0;

/// Where messages' identities start: past the wired lines, the timer's line and the IPI's.
pub const MSI_BASE: u32 = SOURCES + 3;
/// How many identities the files have, the first of which, 0, is never one.
const IDS: usize = imsic::RISCV_NUM_IDS as usize + 1;
const _: () = assert!(
    MSI_BASE as usize + SOURCES as usize + 1 <= IDS,
    "no room for a message for every line"
);

/// The lines the kernel has enabled, a bit each, which a claim is held to.
static ENABLED: [AtomicUsize; LINE_WORDS] = [const { AtomicUsize::new(0) }; LINE_WORDS];
const LINE_WORDS: usize = (SOURCES as usize + 1).div_ceil(usize::BITS as usize);

fn enabled(line: u32) -> bool {
    let (word, bit) = (
        line as usize / usize::BITS as usize,
        line as usize % usize::BITS as usize,
    );
    line <= SOURCES && ENABLED[word].load(Ordering::Acquire) & 1 << bit != 0
}

fn set_enabled(line: u32, on: bool) {
    let (word, bit) = (
        line as usize / usize::BITS as usize,
        line as usize % usize::BITS as usize,
    );
    if on {
        ENABLED[word].fetch_or(1 << bit, Ordering::Release);
    } else {
        ENABLED[word].fetch_and(!(1 << bit), Ordering::Release);
    }
}

/// The IMSIC's registers, by miselect and mireg.
const EIDELIVERY: usize = 0x70;
const EITHRESHOLD: usize = 0x72;
const EIE0: usize = 0xc0;

fn sourcecfg(line: u32) -> *mut u32 {
    (APLIC + 4 * line as usize) as *mut u32
}

fn target(line: u32) -> *mut u32 {
    (APLIC + 0x3000 + 4 * line as usize) as *mut u32
}

fn write(register: usize, value: u32) {
    // SAFETY: an APLIC register from the devicetree, which only routes interrupts.
    unsafe { (register as *mut u32).write_volatile(value) };
}

/// This hart's IMSIC register `select` to `value`.
fn file_write(select: usize, value: usize) {
    // SAFETY: miselect names one of the interrupt file's registers, and mireg is that register: only
    // what this hart's file lets through changes.
    unsafe { asm!("csrw 0x350, {}", "csrw 0x351, {}", in(reg) select, in(reg) value, options(nostack)) };
}

/// The wired lines' and the messages' identities on in the first hart's file, and nothing else, as the
/// CSRs that reach a file are only its own hart's: a line is enabled from whichever CPU its driver runs
/// on, so it's the APLIC's enable, and `ENABLED` for a message, that say which lines are on. On RV64 the
/// eie registers are the even ones, of 64 bits each.
fn enable_identities() {
    let bits = usize::BITS as usize;
    let ranges = [
        (1, SOURCES as usize),
        (MSI_BASE as usize, (MSI_BASE + SOURCES) as usize),
    ];
    for register in 0..IDS.div_ceil(bits) {
        let mut word = 0usize;
        for bit in 0..bits {
            let id = register * bits + bit;
            if ranges.iter().any(|&(first, last)| (first..=last).contains(&id)) {
                word |= 1 << bit;
            }
        }
        file_write(EIE0 + register * (bits / 32), word);
    }
}

pub fn init() {
    file_write(EIDELIVERY, 1);
    file_write(EITHRESHOLD, 0);
    enable_identities();
    let page = FILE as u64 >> 12;
    write(MSIADDRCFG, page as u32);
    write(MSIADDRCFGH, (page >> 32) as u32 | HART_INDEX_WIDTH << 12);
    write(DOMAINCFG, DOMAINCFG_IE | DOMAINCFG_DM_MSI);
}

/// On, at the line's own identity, which is its only priority, and at its message's.
pub fn enable(line: u32, _level: u32) {
    set_enabled(line, true);
    if line <= SOURCES {
        // SAFETY: APLIC registers of a source the kernel checked the range of.
        unsafe {
            sourcecfg(line).write_volatile(SM_LEVEL_HIGH);
            target(line).write_volatile(HART << TARGET_HART_SHIFT | line);
        }
    }
    if line <= SOURCES {
        write(SETIENUM, line);
    }
}

pub fn disable(line: u32) {
    set_enabled(line, false);
    if line <= SOURCES {
        write(CLRIENUM, line);
    }
}

/// The most urgent identity pending and enabled, taken: writing mtopei is what clears it.
pub fn claim() -> Option<u32> {
    let top: usize;
    // SAFETY: claims one identity of this hart's file.
    unsafe { asm!("csrrw {}, 0x35c, zero", out(reg) top, options(nostack)) };
    let id = (top >> 16) as u32 & 0x7ff;
    let line = if id >= MSI_BASE { id - MSI_BASE } else { id };
    // Spurious: nothing, or an identity no line the kernel has enabled is behind.
    (id != 0 && enabled(line)).then_some(line)
}

/// A level-sensitive source's message is sent once, when it becomes pending. If its input is still high
/// after the handler, it has to be made pending again, which setipnum does only then: the AIA spec's
/// §4.9.2.
pub fn complete(line: u32) {
    if line <= SOURCES {
        write(SETIPNUM, line);
    }
}
