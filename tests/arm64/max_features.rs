//! What `-cpu max` has that the port doesn't use. That it's all there is what makes this board worth
//! having, and that user mode can't get at it is what the port has to get right by leaving it off.
#![no_std]
#![no_main]

use hermes::domain::MemDomain;
use hermes::thread::{Thread, ThreadEnd};

macro_rules! field {
    ($register:literal, $shift:expr) => {{
        let value: u64;
        // SAFETY: reads a read-only register.
        unsafe { core::arch::asm!(concat!("mrs {}, ", $register), out(reg) value) };
        value >> $shift & 0xf
    }};
}

static DOMAIN: MemDomain = MemDomain::new();

fn uses_sve() {
    // SAFETY: meant to fault. `rdvl x0, #1`, as bytes, as this target has no such instructions.
    unsafe { core::arch::asm!(".inst 0x04bf5020", out("x0") _) };
    hermes::user::exit(0xbad);
}

fn uses_sme() {
    // SAFETY: as above. `smstart`.
    unsafe { core::arch::asm!(".inst 0xd503477f") };
    hermes::user::exit(0xbad);
}

hermes::user_thread!(USES_SVE, stack = 4096, domain = &DOMAIN, priority = 10, uses_sve);
hermes::user_thread!(USES_SME, stack = 4096, domain = &DOMAIN, priority = 10, uses_sme);

/// The fault's class in ESR_EL1, so that it's the feature being off, not something else.
fn fault_class(thread: &'static Thread) -> usize {
    thread.start();
    thread.join();
    match thread.end().unwrap() {
        ThreadEnd::Faulted { cause, .. } => cause >> 26,
        end => panic!("{end:?}"),
    }
}

hermes::ktest! {
    fn the_cpu_has_what_this_board_is_here_for() {
        assert_ne!(field!("id_aa64mmfr1_el1", 20), 0, "PAN");
        assert_ne!(field!("id_aa64pfr1_el1", 0), 0, "BTI");
        assert_ne!(field!("id_aa64pfr0_el1", 32), 0, "SVE");
        assert_ne!(field!("id_aa64pfr1_el1", 24), 0, "SME");
        assert_ne!(field!("id_aa64isar1_el1", 8), 0, "PAuth");
        assert_eq!(field!("id_aa64mmfr0_el1", 0), 6, "52-bit physical addresses");
    }

    fn pan_stays_off_after_an_exception() {
        // Set by taking an exception if SCTLR.SPAN is clear. This code just took plenty.
        hermes::thread::sleep(1);
        let pan: u64;
        // SAFETY: reads a register, by its encoding.
        unsafe { core::arch::asm!("mrs {}, S3_0_C4_C2_3", out(reg) pan) };
        assert_eq!(pan, 0);
    }

    fn user_mode_faults_on_sve() {
        assert_eq!(fault_class(&USES_SVE), 0x19);
    }

    fn user_mode_faults_on_sme() {
        assert_eq!(fault_class(&USES_SME), 0x1d);
    }
}

hermes::ktest_main!("max_features");
