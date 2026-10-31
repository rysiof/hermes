//! With soft float the FP unit stays off, whatever a thread tries, so nothing's owed to it.
#![no_std]
#![no_main]

use hermes::domain::MemDomain;
use hermes::thread::ThreadEnd;

static DOMAIN: MemDomain = MemDomain::new();

fn uses_fp() {
    // SAFETY: meant to fault. `fmov d0, xzr`, as bytes, as this target has no FP instructions.
    unsafe { core::arch::asm!(".inst 0x9e6703e0") };
    hermes::user::exit(0xbad);
}

hermes::user_thread!(USES_FP, stack = 4096, domain = &DOMAIN, priority = 10, uses_fp);

hermes::ktest! {
    fn user_mode_faults_on_fp() {
        USES_FP.start();
        USES_FP.join();
        // EC 0x07 in ESR_EL1: the trap for FP being off, not some other fault.
        match USES_FP.end().unwrap() {
            ThreadEnd::Faulted { cause, .. } => assert_eq!(cause >> 26, 0x07),
            end => panic!("{end:?}"),
        }
    }
}

hermes::ktest_main!("no_fp");
