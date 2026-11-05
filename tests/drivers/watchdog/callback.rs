//! A watchdog that calls something rather than resetting. On the Cortex-M3 board that's the NMI coming
//! in, from QEMU's model of the hardware, with nothing to do with the kernel's own timer.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::time;
use hermes::watchdog::{self, Action, Watchdog, WatchdogError, Window};

// A machine held up for this long while it's being fed would look like a bite.
const TIMEOUT_MS: u64 = 1000;
const GENEROUS_MS: u64 = 20_000;

fn device() -> &'static dyn Watchdog {
    watchdog::get("watchdog0").unwrap()
}

static FIRED: AtomicU32 = AtomicU32::new(0);
static ARG: AtomicU32 = AtomicU32::new(0);
static WHERE: AtomicU32 = AtomicU32::new(0);

fn on_bite(arg: usize) {
    FIRED.fetch_add(1, SeqCst);
    ARG.store(arg as u32, SeqCst);
    WHERE.store(exception_number(), SeqCst);
}

#[cfg(CONFIG_CPU_CORTEX_M)]
fn exception_number() -> u32 {
    let ipsr: u32;
    // SAFETY: only reads the current exception's number.
    unsafe { core::arch::asm!("mrs {}, ipsr", out(reg) ipsr, options(nomem, nostack)) };
    ipsr
}

#[cfg(not(CONFIG_CPU_CORTEX_M))]
fn exception_number() -> u32 {
    0
}

fn wait_ms(ms: u64) {
    let end = time::uptime_millis() + ms;
    while time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    // verifies: HRM-WDT-002
    fn it_is_registered_by_the_device_model() {
        let device = hermes::device::get("watchdog0").unwrap();
        assert!(device.is_ready());
        assert!(device.api::<&'static dyn Watchdog>().is_some());
    }

    // verifies: HRM-WDT-002
    fn not_being_fed_is_noticed_and_being_fed_isnt() {
        FIRED.store(0, SeqCst);
        let channel = device()
            .install_timeout(Window::up_to(TIMEOUT_MS as u32), Action::Callback(on_bite, 0x5a))
            .unwrap();
        device().setup().unwrap();
        let end = time::uptime_millis() + TIMEOUT_MS * 3;
        while time::uptime_millis() < end {
            device().feed(channel).unwrap();
            wait_ms(TIMEOUT_MS / 10);
        }
        assert_eq!(FIRED.load(SeqCst), 0, "it went off while it was being fed");
        device().feed(channel).unwrap();
        // The time since the last feed, by a clock that can't run fast, so it has to be this long.
        let fed = time::uptime_millis();
        while FIRED.load(SeqCst) == 0 {
            assert!(time::uptime_millis() - fed < GENEROUS_MS, "it never went off");
        }
        assert_eq!(ARG.load(SeqCst), 0x5a);
        wait_ms(TIMEOUT_MS * 3);
        assert_eq!(FIRED.load(SeqCst), 1, "it should stop, having told someone");
        device().disable().unwrap();
    }

    // verifies: HRM-WDT-002
    fn disabling_it_means_it_doesnt_go_off() {
        FIRED.store(0, SeqCst);
        device()
            .install_timeout(Window::up_to(TIMEOUT_MS as u32), Action::Callback(on_bite, 0))
            .unwrap();
        device().setup().unwrap();
        device().disable().unwrap();
        wait_ms(TIMEOUT_MS * 3);
        assert_eq!(FIRED.load(SeqCst), 0);
    }

    // verifies: HRM-WDT-002
    fn it_has_to_be_used_in_order() {
        let d = device();
        assert_eq!(d.setup(), Err(WatchdogError::NotInstalled));
        assert_eq!(d.feed(0), Err(WatchdogError::NotRunning));
        assert_eq!(d.disable(), Err(WatchdogError::NotRunning));
    }
}

#[cfg(CONFIG_WATCHDOG_CMSDK)]
hermes::ktest! {
    // verifies: HRM-WDT-002
    fn the_callback_runs_in_the_nmi() {
        FIRED.store(0, SeqCst);
        WHERE.store(0, SeqCst);
        device()
            .install_timeout(Window::up_to(50), Action::Callback(on_bite, 0))
            .unwrap();
        device().setup().unwrap();
        let start = time::uptime_millis();
        while FIRED.load(SeqCst) == 0 {
            assert!(time::uptime_millis() - start < GENEROUS_MS, "it never went off");
        }
        const NMI: u32 = 2;
        assert_eq!(WHERE.load(SeqCst), NMI);
        device().disable().unwrap();
    }

    // Masked interrupts are what a stuck machine has, and it's why this is an NMI.
    // verifies: HRM-WDT-002
    fn it_goes_off_with_interrupts_masked() {
        use hermes::{Arch, Cpu};
        FIRED.store(0, SeqCst);
        device()
            .install_timeout(Window::up_to(50), Action::Callback(on_bite, 0))
            .unwrap();
        device().setup().unwrap();
        let key = Cpu::irq_lock();
        // The timer's masked along with everything else, so nothing but this can say how long.
        let mut spins: u64 = 0;
        while FIRED.load(SeqCst) == 0 {
            spins += 1;
            assert!(spins < 40_000_000_000, "it never went off");
            core::hint::spin_loop();
        }
        Cpu::irq_unlock(key);
        device().disable().unwrap();
    }
}

hermes::ktest_main!("watchdog_callback");
