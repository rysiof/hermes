//! A level-sensitive line still high after its handler, through the AIA's APLIC in MSI mode. The message is
//! sent once, as the source becomes pending; if the device still holds the line, only completing it by
//! `setipnum` sends another. The Goldfish RTC's alarm, set in the past, holds its line until it's cleared,
//! which the handler here only does the third time it's called. And messages: one written to the interrupt
//! file at a line's message identity reaches that line, and one at an identity no enabled line is behind is
//! spurious, not a call of an unconnected line. See §7.72 of docs/DESIGN.md.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

const LINE: u32 = hermes_dt::labels::rtc0::IRQ;
const RTC: usize = hermes_dt::labels::rtc0::REG_ADDR;
const ALARM_LOW: usize = 0x08;
const ALARM_HIGH: usize = 0x0c;
const IRQ_ENABLED: usize = 0x10;
const CLEAR_INTERRUPT: usize = 0x1c;

fn rtc(offset: usize, value: u32) {
    // SAFETY: the RTC's registers, from the devicetree, whose driver isn't built.
    unsafe { ((RTC + offset) as *mut u32).write_volatile(value) };
}

static CALLS: AtomicU32 = AtomicU32::new(0);
static MESSAGES: AtomicU32 = AtomicU32::new(0);

/// Lines no device on the machine has.
const QUIET: u32 = 20;
const UNCONNECTED: u32 = 21;

/// A message, as a PCIe device would write it.
fn send(identity: u32) {
    use hermes_drivers::intc::aia::FILE;
    // SAFETY: the first hart's interrupt file, whose first word makes the identity written pending.
    unsafe { (FILE as *mut u32).write_volatile(identity) };
}

fn on_message() {
    MESSAGES.fetch_add(1, SeqCst);
}

/// Leaves the line high the first two times.
fn on_alarm() {
    if CALLS.fetch_add(1, SeqCst) + 1 >= 3 {
        rtc(IRQ_ENABLED, 0);
        rtc(CLEAR_INTERRUPT, 1);
    }
}

hermes::ktest! {
    fn a_line_still_high_comes_again() {
        hermes::irq::connect(LINE, 1, on_alarm).unwrap();
        rtc(IRQ_ENABLED, 1);
        rtc(ALARM_HIGH, 0);
        rtc(ALARM_LOW, 0);
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(2_000);
        while CALLS.load(SeqCst) < 3 {
            assert!(hermes::time::now() < deadline, "called {} times", CALLS.load(SeqCst));
            core::hint::spin_loop();
        }
        // And no more, once it's low.
        hermes::thread::sleep(50);
        assert_eq!(CALLS.load(SeqCst), 3);
        hermes::irq::disconnect(LINE);
    }

    fn a_message_reaches_its_line() {
        use hermes_drivers::intc::aia::MSI_BASE;
        hermes::irq::connect(QUIET, 1, on_message).unwrap();
        send(MSI_BASE + QUIET);
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(2_000);
        while MESSAGES.load(SeqCst) == 0 {
            assert!(hermes::time::now() < deadline, "the message never came");
            core::hint::spin_loop();
        }
        hermes::thread::sleep(20);
        assert_eq!(MESSAGES.load(SeqCst), 1);
        hermes::irq::disconnect(QUIET);
    }

    // Each would be a call of a line nothing's connected to, which the kernel stops for: the message for a
    // line that isn't, the wired line itself, and the numbers the kernel has for the timer and the IPI.
    fn an_identity_no_line_is_behind_is_spurious() {
        use hermes_drivers::intc::aia::{MSI_BASE, SOURCES};
        let before = MESSAGES.load(SeqCst);
        for identity in [MSI_BASE + UNCONNECTED, UNCONNECTED, SOURCES + 1, SOURCES + 2, MSI_BASE + QUIET] {
            send(identity);
        }
        hermes::thread::sleep(50);
        assert_eq!(MESSAGES.load(SeqCst), before);
    }
}

hermes::ktest_main!("aia_level");
