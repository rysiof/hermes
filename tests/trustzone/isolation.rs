//! What Non-secure state can't touch, and that the Secure image hears of each attempt: secure RAM
//! and code at either alias, and a peripheral kept Secure, at either alias. Each layer is
//! tried where it's the one that decides: the IDAU and the SAU by address, the MPC within the SAU's
//! window of SSRAM, and the PPC within its window of peripherals. See docs/DESIGN.md §7.40.
#![no_std]
#![no_main]

use core::arch::asm;
use hermes::tz::{self, Fault, FaultKind};
use hermes_tz::abi::{bfsr, sfsr};

/// The Secure alias is the Non-secure address with bit 28 set.
const SECURE_ALIAS: usize = 1 << 28;
const SECURE_SRAM: usize = hermes_dt::labels::secure_sram::REG_ADDR;
const SECURE_FLASH: usize = hermes_dt::labels::secure_flash::REG_ADDR;
/// UART1, which isn't in this board's devicetree, so the Secure image keeps it.
const UART1: usize = 0x4020_1000;
/// SECPPCINTSTAT's bit for the APB expansion PPC that UART1 is behind.
const APB_PPC_EXP1: u32 = 1 << 5;

/// One load, which is the instruction the Secure image steps over if it faults.
fn load(address: usize) -> u32 {
    let value: u32;
    // SAFETY: a single load, which either reads or faults into the Secure image, which has been
    // told to expect it.
    unsafe { asm!("ldr {v}, [{a}]", v = out(reg) value, a = in(reg) address, options(nostack, readonly)) };
    value
}

fn store(address: usize, value: u32) {
    // SAFETY: as for `load`.
    unsafe { asm!("str {v}, [{a}]", v = in(reg) value, a = in(reg) address, options(nostack)) };
}

/// What the Secure image recorded when `access` was made.
fn fault_of(access: impl FnOnce()) -> Option<Fault> {
    tz::expect_fault();
    access();
    tz::last_fault().unwrap()
}

hermes::ktest! {
    fn the_secure_image_speaks_this_abi() {
        tz::check_version().unwrap();
    }

    fn its_own_memory_and_console_raise_nothing() {
        static WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(7);
        let fault = fault_of(|| {
            store(WORD.as_ptr() as usize, 8);
            assert_eq!(load(WORD.as_ptr() as usize), 8);
        });
        assert_eq!(fault, None);
    }

    fn secure_ram_at_its_secure_alias_is_a_securefault() {
        let fault = fault_of(|| {
            load(SECURE_SRAM);
        })
        .expect("Non-secure state read Secure RAM");
        assert_eq!(fault.kind, FaultKind::SecureFault);
        assert!(fault.status & sfsr::AUVIOL != 0, "SFSR {:#x}", fault.status);
    }

    fn secure_code_at_its_nonsecure_alias_is_a_securefault() {
        // The SAU opens only the Non-secure image's half of SSRAM1, so the Secure half is refused
        // by attribution, before its MPC is asked.
        let fault = fault_of(|| {
            load(SECURE_FLASH & !SECURE_ALIAS);
        })
        .expect("Non-secure state read the Secure image's code");
        assert_eq!(fault.kind, FaultKind::SecureFault);
        assert!(fault.status & sfsr::AUVIOL != 0, "SFSR {:#x}", fault.status);
    }

    fn secure_ram_at_its_nonsecure_alias_is_a_busfault_from_its_mpc() {
        // The SAU marks both expansion SSRAMs Non-secure, and SSRAM2's MPC keeps it Secure: its
        // first block, and its last, which the Secure image doesn't use.
        let first = SECURE_SRAM & !SECURE_ALIAS;
        let last = first + hermes_dt::labels::secure_sram::REG_SIZE - 4;
        for (address, write) in [(first, false), (first, true), (last, false), (last, true)] {
            let fault = fault_of(|| {
                if write {
                    store(address, 0xdead_beef);
                } else {
                    load(address);
                }
            })
            .expect("Non-secure state reached Secure RAM through its Non-secure alias");
            assert_eq!(fault.kind, FaultKind::BusFault);
            assert!(fault.status & bfsr::PRECISERR != 0, "BFSR {:#x}", fault.status);
            assert!(fault.status & bfsr::BFARVALID != 0, "BFSR {:#x}", fault.status);
            assert_eq!(fault.address as usize, address);
        }
    }

    fn a_secure_peripheral_at_its_secure_alias_is_a_securefault() {
        let fault = fault_of(|| {
            load(UART1 | SECURE_ALIAS);
        })
        .expect("Non-secure state reached UART1 at its Secure alias");
        assert_eq!(fault.kind, FaultKind::SecureFault);
        assert!(fault.status & sfsr::AUVIOL != 0, "SFSR {:#x}", fault.status);
    }

    fn a_secure_peripheral_at_its_nonsecure_alias_is_refused_by_its_ppc() {
        // On QEMU the PPC reads as zero and ignores writes, rather than the bus error SECRESPCFG
        // asks for, and raises its interrupt, which the Secure image takes.
        for write in [false, true] {
            let fault = fault_of(|| {
                if write {
                    store(UART1, 0x55);
                } else {
                    load(UART1);
                }
            })
            .expect("Non-secure state reached UART1, which the Secure image keeps");
            assert_eq!(fault.kind, FaultKind::PpcViolation);
            assert_eq!(fault.status, APB_PPC_EXP1);
        }
    }

    fn the_secure_image_reads_only_what_the_caller_could() {
        static FLAG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
        assert_eq!(tz::wait_flag(FLAG.as_ptr() as usize, 10), Ok(1));
        assert_eq!(tz::wait_flag(SECURE_SRAM, 10), Err(tz::Error::Refused));
        // TT knows only the SAU and the IDAU, which call this Non-secure: the MPC behind it would
        // refuse the Secure image's read too, so the image checks against what it gave away.
        assert_eq!(tz::wait_flag(SECURE_SRAM & !SECURE_ALIAS, 10), Err(tz::Error::Refused));
        assert_eq!(tz::wait_flag(SECURE_FLASH & !SECURE_ALIAS, 10), Err(tz::Error::Refused));
    }
}

hermes::ktest_main!("trustzone_isolation");
