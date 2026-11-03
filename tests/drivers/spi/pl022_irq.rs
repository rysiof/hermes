//! The PL022 with `CONFIG_SPI_PL022_INTERRUPT`, on QEMU's model, in its own loopback mode: the caller
//! sleeps and the interrupt moves the FIFOs. QEMU's model moves every frame inside the write that sends
//! it, so a transaction is over as fast as the interrupts can come, one after the other, and nothing
//! else gets to run in between: what's shown here is that the interrupt does the work and gets it
//! right, not that a transaction takes time someone else could use. `pl022.rs` and `nor_pl022.rs` run
//! as well with this on, by their `_by_interrupt` targets.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::spi::{self, SpiConfig, SpiController};
use hermes_drivers::spi::pl022::{soc_spi_40020000 as spi_apb, soc_spi_40021000 as spi_lcd};

const LOOP: SpiConfig = SpiConfig::new(1_000_000).loopback();

fn controller(name: &str) -> &'static (dyn SpiController + Sync) {
    spi::get(name).expect("it should have started")
}

fn pattern(seed: u8) -> [u8; 1000] {
    core::array::from_fn(|i| (i as u8).wrapping_mul(seed).wrapping_add(seed))
}

static OTHER_DONE: AtomicBool = AtomicBool::new(false);

fn other() {
    let tx = pattern(7);
    let mut rx = [0; 1000];
    for _ in 0..5 {
        controller("spi_lcd").transceive(&LOOP, None, &tx, &mut rx).unwrap();
        assert_eq!(rx, tx);
    }
    OTHER_DONE.store(true, SeqCst);
}

hermes::thread!(OTHER, stack = 8192, priority = 16, other);

hermes::ktest! {
    fn a_long_transaction_is_moved_by_the_interrupt_a_fifo_at_a_time() {
        let before = spi_apb::CONTROLLER.interrupts();
        let tx = pattern(31);
        let mut rx = [0; 1000];
        let started = hermes::time::uptime_millis();
        controller("spi_apb").transceive(&LOOP, None, &tx, &mut rx).unwrap();
        // The last interrupt woke the caller: its two seconds of waiting didn't run out first.
        assert!(hermes::time::uptime_millis() - started < 1000, "woken by its time running out");
        assert_eq!(rx, tx);
        let interrupts = spi_apb::CONTROLLER.interrupts() - before;
        // Eight frames on their way at most, and the first eight go from the caller.
        assert!(interrupts as usize >= 1000 / 8 - 1, "{} interrupts", interrupts);
    }

    fn a_half_duplex_transfer_keeps_only_what_comes_after_the_command() {
        let mut input = [0; 5];
        controller("spi_apb").transfer(&LOOP, None, &[1, 2, 3], &[4, 5], &mut input).unwrap();
        // In loopback what comes back for the reading part is the zeros sent for it.
        assert_eq!(input, [0; 5]);
        let mut back = [0xee; 3];
        controller("spi_apb").transceive(&LOOP, None, &[9, 8, 7], &mut back).unwrap();
        assert_eq!(back, [9, 8, 7]);
    }

    fn a_transaction_shorter_than_half_a_fifo_still_ends() {
        for length in 1..=9 {
            let tx: [u8; 9] = core::array::from_fn(|i| i as u8 + length as u8);
            let mut rx = [0; 9];
            controller("spi_apb").transceive(&LOOP, None, &tx[..length], &mut rx[..length]).unwrap();
            assert_eq!(rx[..length], tx[..length], "{} frames", length);
        }
    }

    fn two_controllers_on_one_line_each_finish_their_own() {
        // spi_apb and spi_lcd are on different lines; spi_lcd shares its line with spi_adc.
        let before = spi_lcd::CONTROLLER.interrupts();
        OTHER.start();
        let tx = pattern(3);
        let mut rx = [0; 1000];
        for _ in 0..5 {
            controller("spi_apb").transceive(&LOOP, None, &tx, &mut rx).unwrap();
            assert_eq!(rx, tx);
        }
        let deadline = hermes::time::uptime_millis() + 5000;
        while !OTHER_DONE.load(SeqCst) {
            assert!(hermes::time::uptime_millis() < deadline, "the other never finished");
            hermes::thread::sleep(1);
        }
        assert!(spi_lcd::CONTROLLER.interrupts() > before);
    }
}

hermes::ktest_main!("spi_pl022_irq");
