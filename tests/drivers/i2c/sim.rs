//! A simulated bus, on every board: what's above an I2C bus, through the device model, with the real
//! bit-banging code moving simulated wires. It's all software, including the chip on the end, so this
//! says nothing about hardware. `versatile.rs` and `ich9.rs` are for that.
#![no_std]
#![no_main]

use hermes::i2c::{self, I2cBus, I2cError, I2cMsg};
use hermes_drivers::i2c::sim::sim_i2c0::BUS as SIM;

const CHIP: u8 = 0x50;
const NOBODY: u8 = 0x51;

fn bus() -> &'static (dyn I2cBus + Sync) {
    i2c::get("sim_i2c0").expect("it should have started")
}

/// A chip that's writing doesn't answer, so a test that writes has to wait.
fn wait_until_written() {
    while !bus().probe(CHIP).unwrap() {}
}

hermes::ktest! {
    fn found_by_label_and_by_path() {
        let device = hermes::device::get("sim_i2c0").unwrap();
        assert!(device.is_ready());
        assert_eq!(hermes::device::get(device.path()).unwrap().path(), device.path());
    }

    fn nobody_at_an_address_is_reported() {
        assert_eq!(bus().write(NOBODY, &[0]), Err(I2cError::AddressNack));
        assert_eq!(bus().read(NOBODY, &mut [0]), Err(I2cError::AddressNack));
        assert_eq!(bus().probe(NOBODY), Ok(false));
    }

    fn nonsense_is_refused() {
        assert_eq!(bus().write(0x80, &[0]), Err(I2cError::InvalidMessage));
        assert_eq!(bus().read(CHIP, &mut []), Err(I2cError::InvalidMessage));
        assert_eq!(bus().transfer(CHIP, &mut []), Err(I2cError::InvalidMessage));
    }

    fn write_then_read_back_by_each_shape_of_transfer() {
        wait_until_written();
        bus().write(CHIP, &[0x10, 1, 2, 3, 4]).unwrap();
        wait_until_written();
        let mut back = [0; 4];
        bus().write_read(CHIP, &[0x10], &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
        // Carrying on from where the last one got to.
        bus().write(CHIP, &[0x12]).unwrap();
        let mut one = [0];
        bus().read(CHIP, &mut one).unwrap();
        assert_eq!(one, [3]);
        // Which only comes right if that read told the chip to stop after one byte.
        bus().read(CHIP, &mut one).unwrap();
        assert_eq!(one, [4]);
        let (mut two, mut three) = ([0; 1], [0; 2]);
        bus().transfer(CHIP, &mut [I2cMsg::Write(&[0x11]), I2cMsg::Read(&mut two), I2cMsg::Read(&mut three)]).unwrap();
        assert_eq!((two, three), ([2], [3, 4]));
    }

    fn what_was_on_the_wires_kept_to_the_rules() {
        bus().probe(CHIP).unwrap();
        assert_eq!(SIM.with_wires(|wires| wires.violations()), Ok(0));
    }
}

#[cfg(CONFIG_MULTITHREADING)]
mod threads {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use hermes::irq;
    use hermes::irq::IrqClaim;
    use hermes::thread;

    /// Longer than a thread waiting for the bus sleeps for, so that it tries again while this has it.
    fn let_others_run() {
        thread::sleep(5);
    }

    static RUNS_DONE: AtomicU32 = AtomicU32::new(0);

    fn writes_and_reads(at: u8, fill: u8) {
        for round in 0..8u8 {
            let value = fill.wrapping_add(round);
            wait_for_chip();
            let message = [at, value, value, value, value];
            bus().write(CHIP, &message).unwrap();
            wait_for_chip();
            let mut back = [0; 4];
            bus().write_read(CHIP, &[at], &mut back).unwrap();
            assert_eq!(back, [value; 4], "another thread got onto the wires");
        }
        RUNS_DONE.fetch_add(1, SeqCst);
    }

    fn wait_for_chip() {
        while !bus().probe(CHIP).unwrap() {
            thread::yield_now();
        }
    }

    fn first() {
        writes_and_reads(0x80, 0x10);
    }

    fn second() {
        writes_and_reads(0x90, 0x70);
    }

    hermes::thread!(FIRST, stack = 4096, priority = 5, first);
    hermes::thread!(SECOND, stack = 4096, priority = 5, second);

    static RESULT_IN_HANDLER: AtomicU32 = AtomicU32::new(0);
    static ASK_IN_HANDLER: AtomicBool = AtomicBool::new(false);

    fn handler(_arg: usize) -> IrqClaim {
        if ASK_IN_HANDLER.swap(false, SeqCst) {
            let answer = bus().probe(CHIP);
            RESULT_IN_HANDLER.store(if answer == Err(I2cError::Busy) { 1 } else { 2 }, SeqCst);
            return IrqClaim::Handled;
        }
        IrqClaim::NotMine
    }

    hermes::irq_connect_shared!(line = hermes::irq::SOFT_LINE, priority = 1, handler, 0);

    fn raise_while_holding_the_bus() {
        ASK_IN_HANDLER.store(true, SeqCst);
        irq::raise_soft();
        // Sleeping, as the simulator's interrupts only come when its thread gives way.
        while RESULT_IN_HANDLER.load(SeqCst) == 0 {
            thread::sleep(1);
        }
    }

    hermes::ktest! {
        fn threads_take_turns_on_the_wires() {
            RUNS_DONE.store(0, SeqCst);
            SIM.set_transfer_hook(Some(let_others_run));
            FIRST.start();
            SECOND.start();
            FIRST.join();
            SECOND.join();
            SIM.set_transfer_hook(None);
            assert_eq!(RUNS_DONE.load(SeqCst), 2);
            assert_eq!(SIM.with_wires(|wires| wires.violations()), Ok(0));
        }

        fn a_handler_is_told_the_bus_is_busy_rather_than_waiting() {
            SIM.set_transfer_hook(Some(raise_while_holding_the_bus));
            bus().write_read(CHIP, &[0], &mut [0, 0, 0, 0, 0, 0]).unwrap();
            SIM.set_transfer_hook(None);
            assert_eq!(RESULT_IN_HANDLER.load(SeqCst), 1);
        }
    }
}

#[cfg(not(CONFIG_MULTITHREADING))]
hermes::ktest! {
    fn with_no_threads_a_held_bus_is_only_ever_busy() {
        // Something has it, and with nothing else to run, it could never come free.
        SIM.with_wires(|_| {
            assert_eq!(bus().probe(CHIP), Err(I2cError::Busy));
        })
        .unwrap();
        bus().probe(CHIP).unwrap();
    }
}

hermes::ktest_main!("i2c_sim");
