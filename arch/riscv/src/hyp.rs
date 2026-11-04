//! The hypervisor extension's way into a guest and back: a world switch, and its CSRs by number.
//!
//! [`enter`] saves what the kernel's calling convention keeps, points `stvec` at the way back, loads
//! every register of the guest's, and `sret`s with `hstatus.SPV` set, into VS-mode. Anything the guest
//! traps for that isn't delegated to it, and every interrupt of the host's, which while a guest runs
//! is taken whatever `sstatus.SIE` says, comes back to `__hyp_exit`, which saves the guest's registers
//! and returns from `enter` as if it had been a call. What the trap was is in `scause`, `stval`,
//! `htval` and `htinst`, still, for the caller to read with interrupts off.
//!
//! `sscratch` is the kernel's: zero while in the kernel, as the trap entry wants. For as long as a
//! guest runs it's the guest's registers instead, and nothing else can be trapping to look at it.
//! See section 7.48 of docs/DESIGN.md.

use core::arch::global_asm;

/// Every register of a guest's, and what's kept of the host's while the guest runs. The offsets are
/// the assembly's below.
#[repr(C)]
pub struct GuestRegs {
    /// x0 to x31, by number: `x[10]` is a0. `x[0]` is never loaded.
    pub x: [usize; 32],
    pub pc: usize,
    host: [usize; 16],
    host_stvec: usize,
}

impl GuestRegs {
    pub const fn new() -> Self {
        Self {
            x: [0; 32],
            pc: 0,
            host: [0; 16],
            host_stvec: 0,
        }
    }
}

impl Default for GuestRegs {
    fn default() -> Self {
        Self::new()
    }
}

/// CSRs by number, as the assembler would want the extensions named in the target to know them.
pub mod csr {
    pub const SSTATUS: u16 = 0x100;
    pub const STIMECMP: u16 = 0x14d;
    pub const SCAUSE: u16 = 0x142;
    pub const STVAL: u16 = 0x143;
    pub const VSSTATUS: u16 = 0x200;
    pub const VSIE: u16 = 0x204;
    pub const VSTVEC: u16 = 0x205;
    pub const VSSCRATCH: u16 = 0x240;
    pub const VSEPC: u16 = 0x241;
    pub const VSCAUSE: u16 = 0x242;
    pub const VSTVAL: u16 = 0x243;
    pub const VSTIMECMP: u16 = 0x24d;
    pub const VSATP: u16 = 0x280;
    pub const HSTATUS: u16 = 0x600;
    pub const HEDELEG: u16 = 0x602;
    pub const HIDELEG: u16 = 0x603;
    pub const HTIMEDELTA: u16 = 0x605;
    pub const HCOUNTEREN: u16 = 0x606;
    pub const HENVCFG: u16 = 0x60a;
    pub const HTVAL: u16 = 0x643;
    pub const HVIP: u16 = 0x645;
    pub const HTINST: u16 = 0x64a;
    pub const HGATP: u16 = 0x680;
}

/// Reads CSR number `N`.
#[inline(always)]
pub fn read<const N: u16>() -> usize {
    let value: usize;
    // SAFETY: reading a CSR changes nothing, and every one named in `csr` exists with the extension.
    unsafe { core::arch::asm!("csrr {}, {n}", out(reg) value, n = const N, options(nomem, nostack, preserves_flags)) };
    value
}

/// Writes CSR number `N`.
///
/// # Safety
///
/// What the CSR does is the caller's to have thought about: these decide what a guest can reach.
#[inline(always)]
pub unsafe fn write<const N: u16>(value: usize) {
    // SAFETY: the caller's.
    unsafe { core::arch::asm!("csrw {n}, {}", in(reg) value, n = const N, options(nomem, nostack, preserves_flags)) };
}

/// Sets bits of CSR number `N`.
///
/// # Safety
///
/// As [`write`].
#[inline(always)]
pub unsafe fn set<const N: u16>(bits: usize) {
    // SAFETY: the caller's.
    unsafe { core::arch::asm!("csrs {n}, {}", in(reg) bits, n = const N, options(nomem, nostack, preserves_flags)) };
}

/// Forgets every G-stage translation of every guest, as after a guest's tables or `hgatp` changes.
#[inline(always)]
pub fn hfence_gvma() {
    // SAFETY: only drops cached translations. `hfence.gvma zero, zero`, by its encoding, which needs no
    // extension in the target.
    unsafe { core::arch::asm!(".word 0x62000073", options(nostack, preserves_flags)) };
}

unsafe extern "C" {
    fn hermes_hyp_enter(regs: *mut GuestRegs);
}

/// Runs the guest whose registers these are until it traps to the hypervisor.
///
/// # Safety
///
/// Interrupts are off. `hgatp`, `hstatus` with SPV, `sstatus.SPP` and every VS CSR are the guest's,
/// and `regs.pc` is where it's to go on. On return the trap's CSRs say why it came back.
pub unsafe fn enter(regs: &mut GuestRegs) {
    // SAFETY: the caller's; the assembly comes back here with every register the ABI keeps.
    unsafe { hermes_hyp_enter(regs) };
}

global_asm!(
    r#"
    .equ PC, 32 * 8
    .equ HOST, 33 * 8
    .equ HOST_STVEC, 49 * 8

    .section .text.hyp, "ax"
    .balign 4
    .global hermes_hyp_enter
hermes_hyp_enter:
    sd ra, HOST + 0 * 8(a0)
    sd sp, HOST + 1 * 8(a0)
    sd gp, HOST + 2 * 8(a0)
    sd tp, HOST + 3 * 8(a0)
    sd s0, HOST + 4 * 8(a0)
    sd s1, HOST + 5 * 8(a0)
    sd s2, HOST + 6 * 8(a0)
    sd s3, HOST + 7 * 8(a0)
    sd s4, HOST + 8 * 8(a0)
    sd s5, HOST + 9 * 8(a0)
    sd s6, HOST + 10 * 8(a0)
    sd s7, HOST + 11 * 8(a0)
    sd s8, HOST + 12 * 8(a0)
    sd s9, HOST + 13 * 8(a0)
    sd s10, HOST + 14 * 8(a0)
    sd s11, HOST + 15 * 8(a0)
    la t0, __hyp_exit
    csrrw t0, stvec, t0
    sd t0, HOST_STVEC(a0)
    ld t0, PC(a0)
    csrw sepc, t0
    csrw sscratch, a0
    .irp n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31
    ld x\n, \n * 8(a0)
    .endr
    ld a0, 10 * 8(a0)
    sret

    .balign 4
__hyp_exit:
    csrrw a0, sscratch, a0
    .irp n, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31
    sd x\n, \n * 8(a0)
    .endr
    csrr t0, sscratch
    sd t0, 10 * 8(a0)
    csrw sscratch, zero
    csrr t0, sepc
    sd t0, PC(a0)
    ld t0, HOST_STVEC(a0)
    csrw stvec, t0
    ld ra, HOST + 0 * 8(a0)
    ld sp, HOST + 1 * 8(a0)
    ld gp, HOST + 2 * 8(a0)
    ld tp, HOST + 3 * 8(a0)
    ld s0, HOST + 4 * 8(a0)
    ld s1, HOST + 5 * 8(a0)
    ld s2, HOST + 6 * 8(a0)
    ld s3, HOST + 7 * 8(a0)
    ld s4, HOST + 8 * 8(a0)
    ld s5, HOST + 9 * 8(a0)
    ld s6, HOST + 10 * 8(a0)
    ld s7, HOST + 11 * 8(a0)
    ld s8, HOST + 12 * 8(a0)
    ld s9, HOST + 13 * 8(a0)
    ld s10, HOST + 14 * 8(a0)
    ld s11, HOST + 15 * 8(a0)
    ret
    "#
);
