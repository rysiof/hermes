//! A simulated port, on every board: what's above a GPIO port, through the device model. It's all
//! software, so this says nothing about hardware. `pl061.rs` and `fpgaio.rs` are for that.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes_drivers::gpio::sim::sim_gpio0::PORT as SIM;

// Pins are given out per case, as cases don't run in source order, and this port lasts the whole run.
fn port() -> &'static (dyn GpioPort + Sync) {
    gpio::get("sim_gpio0").expect("it should have started")
}

static EVENTS: AtomicU32 = AtomicU32::new(0);
static LAST_PINS: AtomicU32 = AtomicU32::new(0);
static LAST_ARG: AtomicUsize = AtomicUsize::new(0);

fn count(pins: u32, arg: usize) {
    EVENTS.fetch_add(1, SeqCst);
    LAST_PINS.store(pins, SeqCst);
    LAST_ARG.store(arg, SeqCst);
}

static SECOND: AtomicU32 = AtomicU32::new(0);

fn count_second(_pins: u32, _arg: usize) {
    SECOND.fetch_add(1, SeqCst);
}

static REMOVER_RUNS: AtomicU32 = AtomicU32::new(0);
static REMOVER_ID: AtomicU32 = AtomicU32::new(0);

/// A callback can use the port it was called from, including to take itself off it.
fn remove_myself(_pins: u32, _arg: usize) {
    REMOVER_RUNS.fetch_add(1, SeqCst);
    port()
        .remove_callback(gpio::CallbackId(REMOVER_ID.load(SeqCst) as u8))
        .unwrap();
}

hermes::ktest! {
    fn found_by_label_and_by_path() {
        let device = hermes::device::get("sim_gpio0").unwrap();
        assert!(device.is_ready());
        assert_eq!(hermes::device::get(device.path()).unwrap().path(), device.path());
        assert_eq!(port().pin_count(), 8);
    }

    fn outputs_and_toggling() {
        let port = port();
        port.configure(0, PinConfig::output(true)).unwrap();
        assert!(port.get(0).unwrap());
        port.set(0, false).unwrap();
        assert!(!port.get(0).unwrap());
        port.toggle(0).unwrap();
        assert!(port.get(0).unwrap());
    }

    fn active_low_is_logical() {
        let port = port();
        port.configure(1, PinConfig::output(true).active_low()).unwrap();
        assert!(port.get(1).unwrap());
        port.set(1, false).unwrap();
        assert!(!port.get(1).unwrap());
    }

    fn what_cannot_be_done_is_refused() {
        let port = port();
        port.configure(2, PinConfig::input()).unwrap();
        assert_eq!(port.set(2, true), Err(GpioError::NotOutput));
        assert_eq!(port.toggle(2), Err(GpioError::NotOutput));
        assert_eq!(port.configure(8, PinConfig::input()), Err(GpioError::InvalidPin));
        assert_eq!(port.get(8), Err(GpioError::InvalidPin));
        assert_eq!(port.interrupt_configure(8, PinInterrupt::EdgeBoth), Err(GpioError::InvalidPin));
    }

    fn a_pull_decides_where_an_input_rests() {
        let port = port();
        port.configure(3, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(3).unwrap());
    }

    fn callbacks_hear_their_own_pins_with_their_argument() {
        let port = port();
        port.configure(4, PinConfig::input()).unwrap();
        port.configure(5, PinConfig::input()).unwrap();
        let first = port.add_callback(1 << 4, count, 42).unwrap();
        let second = port.add_callback(1 << 4 | 1 << 5, count_second, 0).unwrap();
        port.interrupt_configure(4, PinInterrupt::EdgeToActive).unwrap();
        port.interrupt_configure(5, PinInterrupt::EdgeBoth).unwrap();
        let (events, seconds) = (EVENTS.load(SeqCst), SECOND.load(SeqCst));

        SIM.drive(4, true).unwrap();
        assert_eq!(EVENTS.load(SeqCst), events + 1);
        assert_eq!(LAST_PINS.load(SeqCst), 1 << 4);
        assert_eq!(LAST_ARG.load(SeqCst), 42);
        assert_eq!(SECOND.load(SeqCst), seconds + 1);

        SIM.drive(4, false).unwrap();
        assert_eq!(EVENTS.load(SeqCst), events + 1, "only on the way up");

        SIM.drive(5, true).unwrap();
        assert_eq!(EVENTS.load(SeqCst), events + 1, "not its pin");
        assert_eq!(SECOND.load(SeqCst), seconds + 2);

        port.remove_callback(first).unwrap();
        port.remove_callback(second).unwrap();
        assert_eq!(port.remove_callback(second), Err(GpioError::NoSuchCallback));
        SIM.drive(5, false).unwrap();
        assert_eq!(SECOND.load(SeqCst), seconds + 2, "removed");
        port.interrupt_configure(4, PinInterrupt::Disabled).unwrap();
        port.interrupt_configure(5, PinInterrupt::Disabled).unwrap();
    }

    fn a_callback_can_remove_itself() {
        let port = port();
        port.configure(6, PinConfig::input()).unwrap();
        let id = port.add_callback(1 << 6, remove_myself, 0).unwrap();
        REMOVER_ID.store(u32::from(id.0), SeqCst);
        port.interrupt_configure(6, PinInterrupt::EdgeBoth).unwrap();
        SIM.drive(6, true).unwrap();
        SIM.drive(6, false).unwrap();
        assert_eq!(REMOVER_RUNS.load(SeqCst), 1);
        port.interrupt_configure(6, PinInterrupt::Disabled).unwrap();
    }

    fn slots_run_out_and_come_back() {
        let port = port();
        let mut ids = [None; 8];
        let mut taken = 0;
        for id in &mut ids {
            match port.add_callback(0, count, 0) {
                Ok(new) => {
                    *id = Some(new);
                    taken += 1;
                }
                Err(error) => assert_eq!(error, GpioError::NoCallbackSlot),
            }
        }
        assert!(taken >= 1 && taken < 8, "it has a few slots");
        for id in ids.into_iter().flatten() {
            port.remove_callback(id).unwrap();
        }
        let again = port.add_callback(0, count, 0).unwrap();
        port.remove_callback(again).unwrap();
    }
}

hermes::ktest_main!("gpio_sim");
