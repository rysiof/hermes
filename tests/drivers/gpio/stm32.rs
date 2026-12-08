//! STM32's GPIO, with EXTI and SYSCFG, under QEMU's models of the L4's, on `disco_l475_iot1`.
//!
//! Ports D and E, whose pins QEMU's board leaves to whoever wants them. An input is moved from outside the machine
//! by the test bench, through qtest's `set_irq_in` on the port's own input lines, and let go by QOM's
//! `disconnected-pins`; what it reads is IDR, which QEMU works out from the mode, the pull and what's outside, as
//! its `update_gpio_idr` has it. Each edge goes from the port to SYSCFG, which passes it on only from the port its
//! EXTICR names, to EXTI, and to the NVIC on one of seven lines: pins 0 to 4 each their own, 5 to 9 one and 10 to
//! 15 another. Nothing here sleeps: each case waits a bounded time for what it wants, or for what it mustn't get.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::gpio::{self, GpioError, GpioPort, PinConfig, PinInterrupt, Pull};
use hermes::test::bench;
use hermes::{Arch, Cpu};
use hermes_dt::labels::exti;

/// Long enough for an interrupt that was coming, by QEMU's real time.
const QUIET_MS: u64 = 20;
const PATIENCE_MS: u64 = 3000;

fn port(name: &str) -> &'static (dyn GpioPort + Sync) {
    gpio::get(name).expect("it should have started")
}

fn d() -> &'static (dyn GpioPort + Sync) {
    port("gpiod")
}

fn e() -> &'static (dyn GpioPort + Sync) {
    port("gpioe")
}

/// Drives pin `pin` of port `port` ('d' or 'e') from outside the machine.
fn drive(port: char, pin: u8, high: bool) {
    bench(
        "qtest",
        format_args!(
            "set_irq_in /machine/soc/gpio{} unnamed-gpio-in {} {}",
            port, pin, high as u8
        ),
    );
}

/// Lets go of pin `pin` of port `port`, which nothing outside then drives.
fn let_go(port: char, pin: u8) {
    bench(
        "qmp",
        format_args!(
            r#"{{"execute": "qom-set", "arguments": {{"path": "/machine/soc/gpio{}", "property": "disconnected-pins", "value": {}}}}}"#,
            port,
            1u32 << pin
        ),
    );
}

/// Interrupts for each pin, by port D's or E's callback.
static D_HITS: [AtomicU32; 16] = [const { AtomicU32::new(0) }; 16];
static E_HITS: [AtomicU32; 16] = [const { AtomicU32::new(0) }; 16];

fn count(pins: u32, arg: usize) {
    let hits = if arg == 0 { &D_HITS } else { &E_HITS };
    for (pin, hits) in hits.iter().enumerate() {
        if pins & 1 << pin != 0 {
            hits.fetch_add(1, SeqCst);
        }
    }
}

fn d_hits(pin: u8) -> u32 {
    D_HITS[pin as usize].load(SeqCst)
}

fn e_hits(pin: u8) -> u32 {
    E_HITS[pin as usize].load(SeqCst)
}

fn wait_for(what: &str, hits: impl Fn() -> u32, wanted: u32) {
    let deadline = hermes::time::uptime_millis() + PATIENCE_MS;
    while hits() < wanted {
        assert!(
            hermes::time::uptime_millis() < deadline,
            "{what} only got {} of {wanted}",
            hits()
        );
        core::hint::spin_loop();
    }
}

fn quiet() {
    let end = hermes::time::uptime_millis() + QUIET_MS;
    while hermes::time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

/// No EXTI line came with nothing pending on it.
fn no_line_found_nothing() {
    for line in [exti::IRQ, exti::IRQ_1, exti::IRQ_5, exti::IRQ_6] {
        assert_eq!(
            hermes::irq::unclaimed_count(line),
            0,
            "NVIC line {line} came with nothing pending"
        );
    }
}

hermes::ktest! {
    fn the_ports_are_found_with_their_pins() {
        assert!(hermes::device::get("exti").unwrap().is_ready());
        assert_eq!(d().pin_count(), 16);
        assert_eq!(d().configure(16, PinConfig::input()), Err(GpioError::InvalidPin));
        assert!(gpio::get("gpioa").is_none(), "port A isn't enabled");
    }

    fn what_an_output_drives_reads_back_through_the_model() {
        let port = d();
        port.configure(8, PinConfig::output(true)).unwrap();
        port.configure(9, PinConfig::output(false)).unwrap();
        assert!(port.get(8).unwrap());
        assert!(!port.get(9).unwrap());
        port.set(9, true).unwrap();
        port.set(8, false).unwrap();
        assert!(!port.get(8).unwrap());
        assert!(port.get(9).unwrap(), "a pin going low mustn't take its neighbour with it");
        port.toggle(8).unwrap();
        port.toggle(9).unwrap();
        assert!(port.get(8).unwrap());
        assert!(!port.get(9).unwrap());
        port.configure(9, PinConfig::output(true).active_low()).unwrap();
        assert!(port.get(9).unwrap());
        assert_eq!(port.set(10, true), Err(GpioError::NotOutput));
    }

    fn an_input_takes_its_pull_and_what_drives_it() {
        let port = d();
        port.configure(11, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(11).unwrap(), "pulled up, with nothing driving");
        port.configure(11, PinConfig::input().pull(Pull::Down)).unwrap();
        assert!(!port.get(11).unwrap(), "pulled down, with nothing driving");
        drive('d', 11, true);
        assert!(port.get(11).unwrap());
        port.configure(11, PinConfig::input().active_low()).unwrap();
        assert!(!port.get(11).unwrap());
        drive('d', 11, false);
        assert!(port.get(11).unwrap());
        let_go('d', 11);
        port.configure(11, PinConfig::input().pull(Pull::Up)).unwrap();
        assert!(port.get(11).unwrap(), "let go, and pulled up");
    }

    fn rising_and_falling_edges_interrupt_on_their_own_lines() {
        let port = d();
        drive('d', 0, false);
        drive('d', 1, false);
        port.configure(0, PinConfig::input()).unwrap();
        port.configure(1, PinConfig::input()).unwrap();
        let id = port.add_callback(0b11, count, 0).unwrap();
        port.interrupt_configure(0, PinInterrupt::EdgeToActive).unwrap();
        port.interrupt_configure(1, PinInterrupt::EdgeToInactive).unwrap();
        drive('d', 0, true);
        wait_for("pin 0", || d_hits(0), 1);
        drive('d', 1, true);
        quiet();
        assert_eq!(d_hits(1), 0, "a rising edge on a pin watching for falling ones");
        drive('d', 1, false);
        wait_for("pin 1", || d_hits(1), 1);
        drive('d', 0, false);
        quiet();
        assert_eq!((d_hits(0), d_hits(1)), (1, 1));
        port.interrupt_configure(0, PinInterrupt::EdgeBoth).unwrap();
        drive('d', 0, true);
        wait_for("pin 0", || d_hits(0), 2);
        drive('d', 0, false);
        wait_for("pin 0", || d_hits(0), 3);
        port.interrupt_configure(0, PinInterrupt::Disabled).unwrap();
        port.interrupt_configure(1, PinInterrupt::Disabled).unwrap();
        drive('d', 0, true);
        drive('d', 1, true);
        quiet();
        assert_eq!((d_hits(0), d_hits(1)), (3, 1), "disabled, and still interrupting");
        port.remove_callback(id).unwrap();
        no_line_found_nothing();
    }

    fn an_active_low_edge_is_the_line_falling() {
        let port = d();
        // From low, as QEMU's EXTI keeps the level the line last had from whichever port it was, and only sees a
        // change from that: going low first, from high, would be no change to it.
        drive('d', 2, false);
        port.configure(2, PinConfig::input().active_low()).unwrap();
        let id = port.add_callback(1 << 2, count, 0).unwrap();
        port.interrupt_configure(2, PinInterrupt::EdgeToActive).unwrap();
        drive('d', 2, true);
        quiet();
        assert_eq!(d_hits(2), 0, "rising, for an active-low pin, is going inactive");
        drive('d', 2, false);
        wait_for("pin 2", || d_hits(2), 1);
        drive('d', 2, true);
        quiet();
        assert_eq!(d_hits(2), 1);
        port.interrupt_configure(2, PinInterrupt::Disabled).unwrap();
        port.remove_callback(id).unwrap();
    }

    // Pins 5 and 7 share an NVIC line, and 12 has another's: all three made pending at once, with interrupts
    // masked, each is called for once, and no line came to nothing.
    fn pins_that_share_a_line_are_each_called_for() {
        let port = d();
        for pin in [5, 7, 12] {
            drive('d', pin, false);
            port.configure(pin, PinConfig::input()).unwrap();
        }
        let id = port.add_callback(1 << 5 | 1 << 7 | 1 << 12, count, 0).unwrap();
        for pin in [5, 7, 12] {
            port.interrupt_configure(pin, PinInterrupt::EdgeToActive).unwrap();
        }
        let key = Cpu::irq_lock();
        for pin in [5, 7, 12] {
            drive('d', pin, true);
        }
        Cpu::irq_unlock(key);
        wait_for("pin 5", || d_hits(5), 1);
        wait_for("pin 7", || d_hits(7), 1);
        wait_for("pin 12", || d_hits(12), 1);
        quiet();
        assert_eq!((d_hits(5), d_hits(7), d_hits(12)), (1, 1, 1));
        for pin in [5, 7, 12] {
            port.interrupt_configure(pin, PinInterrupt::Disabled).unwrap();
        }
        port.remove_callback(id).unwrap();
        no_line_found_nothing();
    }

    // EXTI's line 3 is one port's pin 3 at a time, by SYSCFG: port E asking while port D has it is told it's busy,
    // and once D lets it go, E's pin is the one that interrupts, and D's no longer does.
    fn a_line_is_one_ports_at_a_time() {
        drive('d', 3, false);
        drive('e', 3, false);
        d().configure(3, PinConfig::input()).unwrap();
        e().configure(3, PinConfig::input()).unwrap();
        let d_id = d().add_callback(1 << 3, count, 0).unwrap();
        let e_id = e().add_callback(1 << 3, count, 1).unwrap();
        d().interrupt_configure(3, PinInterrupt::EdgeBoth).unwrap();
        assert_eq!(e().interrupt_configure(3, PinInterrupt::EdgeBoth), Err(GpioError::Busy));
        e().interrupt_configure(3, PinInterrupt::Disabled).unwrap();
        drive('e', 3, true);
        quiet();
        assert_eq!(e_hits(3), 0, "port E's pin, on port D's line");
        drive('d', 3, true);
        wait_for("port D's pin 3", || d_hits(3), 1);
        d().interrupt_configure(3, PinInterrupt::Disabled).unwrap();
        e().interrupt_configure(3, PinInterrupt::EdgeToInactive).unwrap();
        drive('d', 3, false);
        quiet();
        assert_eq!((d_hits(3), e_hits(3)), (1, 0), "port D's pin, on port E's line");
        drive('e', 3, false);
        wait_for("port E's pin 3", || e_hits(3), 1);
        e().interrupt_configure(3, PinInterrupt::Disabled).unwrap();
        d().remove_callback(d_id).unwrap();
        e().remove_callback(e_id).unwrap();
        no_line_found_nothing();
    }

    // What an output drives goes to SYSCFG too, so its own edges interrupt.
    fn an_outputs_own_edges_interrupt() {
        let port = e();
        port.configure(13, PinConfig::output(false)).unwrap();
        let id = port.add_callback(1 << 13, count, 1).unwrap();
        port.interrupt_configure(13, PinInterrupt::EdgeBoth).unwrap();
        // The first edge can be lost: QEMU's EXTI keeps the level line 13 last had, from port A's PA13, pulled up
        // at reset, until a change from it.
        port.set(13, true).unwrap();
        port.set(13, false).unwrap();
        wait_for("pin 13", || e_hits(13), 1);
        quiet();
        let before = e_hits(13);
        port.toggle(13).unwrap();
        wait_for("pin 13", || e_hits(13), before + 1);
        port.toggle(13).unwrap();
        wait_for("pin 13", || e_hits(13), before + 2);
        // Configuring it again turns its interrupt off.
        port.configure(13, PinConfig::output(true)).unwrap();
        quiet();
        assert_eq!(e_hits(13), before + 2);
        assert_eq!(hermes::irq::unclaimed_count(exti::IRQ_6), 0);
        port.remove_callback(id).unwrap();
    }

    fn levels_are_unsupported() {
        assert_eq!(d().interrupt_configure(4, PinInterrupt::LevelActive), Err(GpioError::Unsupported));
        assert_eq!(d().interrupt_configure(4, PinInterrupt::LevelInactive), Err(GpioError::Unsupported));
    }
}

hermes::ktest_main!("stm32_gpio");
