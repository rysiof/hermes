//! RTIO under the kernel, on every board with threads: the executor's own operations, and iodevs over
//! the simulated I2C and SPI buses, which the worker thread drives. The buses and chips are software,
//! so this says what the context and its iodevs do, and nothing about hardware.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::rtio::{CqeBuf, I2cIodev, RtioError, RtioResult, SpiIodev, Sqe};
use hermes::spi::SpiConfig;
use hermes::time::Timeout;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::i2c::sim::sim_i2c0::BUS as SIM;

hermes::rtio_define!(R, sqes = 8, cqes = 16, pool = 8 * 16);

const CHIP: u8 = 0x50;
static EEPROM: I2cIodev = I2cIodev::new("sim_i2c0", CHIP);
static NOBODY: I2cIodev = I2cIodev::new("sim_i2c0", 0x51);
static NOR: SpiIodev = SpiIodev::new("sim_spi0", SpiConfig::new(1_000_000), None);

/// A buffer of its own for each place this is written, for ever.
macro_rules! buf {
    ($n:expr) => {{
        static mut BUF: [u8; $n] = [0; $n];
        // SAFETY: each test runs once, and this is the only place that takes this buffer.
        unsafe { &mut *core::ptr::addr_of_mut!(BUF) }
    }};
}

const SECOND: Timeout = Timeout::from_millis(1000);

fn take() -> hermes::rtio::Cqe<'static> {
    R.consume_block(SECOND).expect("a completion within a second")
}

/// Waits for the EEPROM to finish writing, which it says by not answering.
fn wait_until_written() {
    let bus = hermes::i2c::get("sim_i2c0").unwrap();
    while !bus.probe(CHIP).unwrap() {}
}

static CALLED: AtomicU32 = AtomicU32::new(0);
static LAST: AtomicUsize = AtomicUsize::new(0);

fn note(last: RtioResult, arg: usize) {
    CALLED.fetch_add(1, SeqCst);
    LAST.store(last.unwrap_or(usize::MAX) * 1000 + arg, SeqCst);
}

hermes::ktest! {
    fn a_chain_of_the_executor_s_own_runs_in_order_and_waits_its_delay() {
        let started = hermes::time::uptime_millis();
        R.prepare(Sqe::nop().chained().userdata(1)).unwrap();
        R.prepare(Sqe::callback(note, 7).chained().userdata(2)).unwrap();
        R.prepare(Sqe::delay(30).chained().userdata(3)).unwrap();
        R.prepare(Sqe::nop().userdata(4)).unwrap();
        assert_eq!(R.submit(4, SECOND), Ok(4));
        assert!(hermes::time::uptime_millis() - started >= 30, "the delay was waited for");
        for expected in 1..=4 {
            let cqe = take();
            assert_eq!((cqe.userdata, cqe.result), (expected, Ok(0)));
        }
        assert_eq!(CALLED.load(SeqCst), 1);
        assert_eq!(LAST.load(SeqCst), 7, "the nop before it went well, with nothing moved");
        assert_eq!(R.in_use(), 0);
    }

    fn an_i2c_transaction_is_one_transfer_with_a_repeated_start() {
        static PAGE: [u8; 9] = [0x10, 1, 2, 3, 4, 5, 6, 7, 8];
        R.prepare(Sqe::write(&EEPROM, &PAGE).userdata(1)).unwrap();
        R.submit(1, SECOND).unwrap();
        let cqe = take();
        assert_eq!(cqe.result, Ok(9));
        assert!(matches!(cqe.buf, CqeBuf::Tx(tx) if tx.len() == 9));
        wait_until_written();
        let into = buf!(8);
        let stops = SIM.with_wires(|wires| wires.stops()).unwrap();
        R.prepare(Sqe::tiny_write(&EEPROM, &[0x10]).unwrap().transaction().userdata(2)).unwrap();
        R.prepare(Sqe::read(&EEPROM, into).userdata(3)).unwrap();
        R.submit(2, SECOND).unwrap();
        // The simulated chip would answer the same to two transfers; only the wires tell them apart.
        assert_eq!(SIM.with_wires(|wires| wires.stops()).unwrap() - stops, 1, "one transfer, one STOP");
        assert_eq!(take().userdata, 2);
        let cqe = take();
        assert_eq!(cqe.result, Ok(9), "both of a unit say what the unit moved");
        let CqeBuf::Rx(rx) = cqe.buf else { panic!("the buffer comes back") };
        assert_eq!(rx, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    fn a_failure_cancels_what_is_chained_after_it_and_gives_its_buffer_back() {
        let into = buf!(4);
        R.prepare(Sqe::read(&NOBODY, buf!(1)).chained().userdata(1)).unwrap();
        R.prepare(Sqe::read(&EEPROM, into).userdata(2)).unwrap();
        R.submit(2, SECOND).unwrap();
        let first = take();
        assert!(matches!(first.result, Err(RtioError::Io(_))), "{:?}", first.result);
        let second = take();
        assert_eq!(second.result, Err(RtioError::Canceled));
        assert!(matches!(second.buf, CqeBuf::Rx(rx) if rx.len() == 4));
    }

    fn an_spi_unit_is_a_command_then_a_read_with_the_chip_selected() {
        let id = buf!(3);
        R.prepare(Sqe::tiny_write(&NOR, &[0x9f]).unwrap().transaction()).unwrap();
        R.prepare(Sqe::read(&NOR, id).userdata(9)).unwrap();
        R.submit(2, SECOND).unwrap();
        assert_eq!(take().result, Ok(4));
        let CqeBuf::Rx(rx) = take().buf else { panic!("the buffer comes back") };
        assert_eq!(rx, [0xef, 0x40, 0x14]);
        static COMMAND: [u8; 4] = [0x9f, 0, 0, 0];
        R.prepare(Sqe::transceive(&NOR, &COMMAND, buf!(4))).unwrap();
        R.submit(1, SECOND).unwrap();
        let CqeBuf::Both { rx, .. } = take().buf else { panic!("both come back") };
        assert_eq!(rx[1..], [0xef, 0x40, 0x14]);
    }

    fn an_spi_unit_that_is_not_one_transaction_is_refused() {
        R.prepare(Sqe::read(&NOR, buf!(1)).transaction()).unwrap();
        R.prepare(Sqe::write(&NOR, &[0x9f])).unwrap();
        R.submit(2, SECOND).unwrap();
        assert_eq!(take().result, Err(RtioError::Invalid));
        assert_eq!(take().result, Err(RtioError::Canceled));
    }

    fn a_pooled_read_holds_its_memory_until_it_is_dropped() {
        R.prepare(Sqe::tiny_write(&NOR, &[0x9f]).unwrap().transaction()).unwrap();
        R.prepare(Sqe::read_pool(&NOR, 3, 3)).unwrap();
        R.submit(2, SECOND).unwrap();
        take();
        let cqe = take();
        let CqeBuf::Pool(bytes) = cqe.buf else { panic!("a pooled read's bytes") };
        assert_eq!(&*bytes, [0xef, 0x40, 0x14]);
        assert_eq!(R.pool_stats().unwrap().allocated, 1);
        drop(bytes);
        assert_eq!(R.pool_stats().unwrap().allocated, 0);
    }

    // The worker's above this thread, and the simulated chip answers at once, so the stream runs until
    // the pool's full of rounds nobody's read yet: then it stops, and says why.
    fn a_multishot_read_that_outruns_its_reader_stops_and_says_so() {
        let handle = R.prepare(Sqe::read_multishot(&NOR, 4, 16).userdata(5)).unwrap();
        R.submit(0, SECOND).unwrap();
        let mut rounds = [const { None }; 8];
        for slot in rounds.iter_mut() {
            let cqe = take();
            assert_eq!((cqe.userdata, cqe.result), (5, Ok(16)));
            // A chip with nothing asked of it sends nothing but ones.
            let CqeBuf::Pool(bytes) = cqe.buf else { panic!("each round has its buffer") };
            assert_eq!(&*bytes, [0xff; 16]);
            *slot = Some(bytes);
        }
        let last = take();
        assert_eq!((last.userdata, last.result), (5, Err(RtioError::NoMemory)));
        assert_eq!(R.stats().overflowed, 0, "the stop wasn't lost");
        assert_eq!(R.in_use(), 0);
        assert_eq!(R.cancel(handle), Err(RtioError::Invalid), "it's over");
        drop(rounds);
        assert_eq!(R.pool_stats().unwrap().allocated, 0, "every round's memory is back");
    }

    fn what_is_cancelled_before_its_turn_never_happens() {
        R.prepare(Sqe::delay(50).chained().userdata(1)).unwrap();
        let write = R.prepare(Sqe::write(&EEPROM, &[0x20, 0xaa]).userdata(2)).unwrap();
        R.submit(0, SECOND).unwrap();
        R.cancel(write).unwrap();
        let first = take();
        assert_eq!((first.userdata, first.result), (1, Ok(0)));
        let second = take();
        assert_eq!((second.userdata, second.result), (2, Err(RtioError::Canceled)));
    }

    fn the_pool_running_out_fails_a_read_rather_than_overwriting() {
        let mut held = [const { None }; 8];
        for slot in held.iter_mut() {
            R.prepare(Sqe::read_pool(&NOR, 16, 16)).unwrap();
            R.submit(1, SECOND).unwrap();
            let CqeBuf::Pool(bytes) = take().buf else { panic!("there's room for eight") };
            *slot = Some(bytes);
        }
        R.prepare(Sqe::read_pool(&NOR, 1, 16)).unwrap();
        R.submit(1, SECOND).unwrap();
        assert_eq!(take().result, Err(RtioError::NoMemory));
        drop(held);
        assert_eq!(R.pool_stats().unwrap().allocated, 0);
    }

    fn a_submission_that_makes_no_sense_is_refused_whole() {
        R.prepare(Sqe::nop().chained()).unwrap();
        assert_eq!(R.submit(0, SECOND), Err(RtioError::Invalid));
        assert_eq!(R.drop_prepared(), 1);
        assert_eq!(R.in_use(), 0);
    }

    fn waiting_for_more_than_will_come_times_out() {
        R.prepare(Sqe::nop()).unwrap();
        assert_eq!(R.submit(2, Timeout::from_millis(20)), Err(RtioError::Timeout));
        take();
    }
}

hermes::ktest_main!("rtio");
