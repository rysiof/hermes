//! An AT24 over a simulated bus, on every board. All the logic is real and so is the bit-banging, but
//! the chip and the wires are software by the same hand, which can only show they agree.
#![no_std]
#![no_main]

use hermes_drivers::i2c::sim::sim_i2c0::BUS as SIM;

const PAGE: usize = 16;
const WORK: usize = 0x80;

fn chip() -> &'static (dyn Eeprom + Sync) {
    hermes::eeprom::get("eeprom0").expect("it should have started")
}

include!("common.rs");

#[cfg(CONFIG_MULTITHREADING)]
mod concurrent {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use hermes::thread;

    const SPAN: usize = 3 * PAGE;
    const AT: usize = 0x400;

    static WRITES_LEFT: AtomicU32 = AtomicU32::new(0);

    /// Runs between the transfers of a request, which is when another request getting in would do harm.
    fn let_others_run() {
        thread::sleep(1);
    }

    /// The two pause for different times, as otherwise they go through their pages exactly in step, and
    /// each only ever looks when both have finished.
    fn writer(seed: u8, pause_ms: u64) {
        let data = [seed; SPAN];
        for _ in 0..10 {
            chip().write(AT, &data).unwrap();
            // The other writer might have replaced this by now, but all of it or none of it.
            let mut back = [0; SPAN];
            chip().read(AT, &mut back).unwrap();
            assert!(back.iter().all(|byte| *byte == back[0]), "{:x?}", back);
            thread::sleep(pause_ms);
        }
        WRITES_LEFT.fetch_sub(1, SeqCst);
    }

    fn writer_a() {
        writer(0x11, 1);
    }

    fn writer_b() {
        writer(0x22, 4);
    }

    hermes::thread!(WRITER_A, stack = 4096, priority = 5, writer_a);
    hermes::thread!(WRITER_B, stack = 4096, priority = 5, writer_b);

    static CUT_IN_HAS_STARTED: AtomicU32 = AtomicU32::new(0);
    static CUT_IN_LEFT: AtomicU32 = AtomicU32::new(0);

    fn cut_in() {
        chip().write(AT, &[0x33; SPAN]).unwrap();
        CUT_IN_LEFT.store(0, SeqCst);
    }

    hermes::thread!(CUT_IN, stack = 4096, priority = 5, cut_in);

    /// Once, in the middle of the first request: starts another, and gives it as long as it takes.
    /// Held off by the lock, as it should be, it's given a while and then left for later.
    fn let_one_cut_in() {
        if CUT_IN_HAS_STARTED.swap(1, SeqCst) == 0 {
            CUT_IN_LEFT.store(1, SeqCst);
            SIM.set_after_transfer_hook(None);
            CUT_IN.start();
            for _ in 0..10 {
                if CUT_IN_LEFT.load(SeqCst) == 0 {
                    break;
                }
                thread::sleep(1);
            }
        }
    }

    hermes::ktest! {
        // Not left to how threads happen to line up: this one's sure to arrive at the worst moment.
        fn a_request_arriving_during_another_waits_its_turn() {
            SIM.set_after_transfer_hook(Some(let_one_cut_in));
            chip().write(AT, &[0x44; SPAN]).unwrap();
            SIM.set_after_transfer_hook(None);
            CUT_IN.join();
            let mut back = [0; SPAN];
            chip().read(AT, &mut back).unwrap();
            assert!(back.iter().all(|byte| *byte == 0x33), "{:x?}", back);
        }
    }

    hermes::ktest! {
        fn two_writers_never_leave_a_mixture() {
            WRITES_LEFT.store(2, SeqCst);
            SIM.set_after_transfer_hook(Some(let_others_run));
            WRITER_A.start();
            WRITER_B.start();
            WRITER_A.join();
            WRITER_B.join();
            SIM.set_after_transfer_hook(None);
            assert_eq!(WRITES_LEFT.load(SeqCst), 0);
            let mut back = [0; SPAN];
            chip().read(AT, &mut back).unwrap();
            let first = back[0];
            assert!(first == 0x11 || first == 0x22);
            assert!(back.iter().all(|byte| *byte == first), "{:x?}", back);
        }
    }
}

hermes::ktest! {
    fn it_starts_and_knows_its_size() {
        assert!(hermes::device::get("eeprom0").unwrap().is_ready());
        assert_eq!(chip().size(), 2048);
    }

    fn requests_past_the_end_are_refused() {
        check_out_of_range();
    }

    fn writes_across_pages_read_back_with_the_neighbours_untouched() {
        check_across_pages();
    }

    fn the_top_of_the_chip_works() {
        check_top_of_chip();
    }

    fn a_read_across_blocks_is_several_transfers() {
        // Real parts of this size roll over between blocks by themselves, but as in Zephyr's driver that
        // isn't relied on, as parts made of several dies don't.
        let at = 0x1f8;
        write_and_check(at, 32, 0x31);
        let starts = SIM.with_wires(|wires| wires.starts()).unwrap();
        let mut back = [0; 32];
        chip().read(at, &mut back).unwrap();
        // An address and a read, each with a START, for each of the two blocks.
        assert_eq!(SIM.with_wires(|wires| wires.starts()).unwrap(), starts + 4);
    }

    fn no_write_ever_ran_over_a_page() {
        check_across_pages();
        assert_eq!(SIM.with_wires(|wires| wires.target().wraps()), Ok(0));
        assert_eq!(SIM.with_wires(|wires| wires.violations()), Ok(0));
    }

    fn it_really_is_in_the_chip() {
        write_and_check(0x700, 4, 0x41);
        let expected = pattern(0x41, 2);
        assert_eq!(SIM.with_wires(|wires| wires.target().memory()[0x702]), Ok(expected));
    }

    fn a_read_only_chip_refuses_writes() {
        let read_only = hermes::eeprom::get("eeprom_ro").unwrap();
        assert_eq!(read_only.write(0, &[1]), Err(EepromError::ReadOnly));
        let mut back = [0];
        read_only.read(0, &mut back).unwrap();
    }
}

hermes::ktest_main!("eeprom_sim");
