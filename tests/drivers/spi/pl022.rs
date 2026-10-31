//! The PL022 under QEMU's model of it, in the machine's five places, with nothing on its bus. Its own
//! loopback mode feeds what goes out back in, through the model's FIFOs and status. That can't see the
//! line itself, or the modes and clock rates, which QEMU only stores: those are only checked as far as
//! its registers holding them. `nor_pl022.rs` has a real chip's model on the end.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::spi::{self, SpiConfig, SpiController, SpiError, SpiMode};
use hermes_dt::labels::spi_apb as apb_node;
use hermes_dt::labels::spi_lcd as lcd_node;
use hermes_dt::labels::spi_shield0 as shield0_node;
use hermes_dt::labels::spi_shield1 as shield1_node;

const CR0: usize = 0x00;
const CR1: usize = 0x04;
const CPSR: usize = 0x10;
const SSE: u32 = 1 << 1;
const LBM: u32 = 1 << 0;
const ALL: [&str; 5] = ["spi_apb", "spi_lcd", "spi_adc", "spi_shield0", "spi_shield1"];

fn controller(name: &str) -> &'static (dyn SpiController + Sync) {
    spi::get(name).expect("it should have started")
}

const LOOP: SpiConfig = SpiConfig::new(1_000_000).loopback();

fn register(base: usize, offset: usize) -> u32 {
    // SAFETY: a register of this device, whose reading has no effect.
    unsafe { ((base + offset) as *const u32).read_volatile() }
}

static A_NOTIFIED: AtomicU32 = AtomicU32::new(0);
static B_NOTIFIED: AtomicU32 = AtomicU32::new(0);
static ARG_SEEN: AtomicUsize = AtomicUsize::new(0);

fn tell_a(arg: usize) {
    ARG_SEEN.store(arg, SeqCst);
    A_NOTIFIED.fetch_add(1, SeqCst);
}

fn tell_b(arg: usize) {
    ARG_SEEN.store(arg, SeqCst);
    B_NOTIFIED.fetch_add(1, SeqCst);
}

fn wait_for(count: &AtomicU32, wanted: u32) {
    let deadline = hermes::time::uptime_millis() + 2000;
    while count.load(SeqCst) < wanted {
        assert!(hermes::time::uptime_millis() < deadline, "the interrupt never came");
        hermes::thread::sleep(1);
    }
}

hermes::ktest! {
    fn all_five_answer_with_their_id_checked() {
        for name in ALL {
            assert!(hermes::device::get(name).unwrap().is_ready(), "{}", name);
        }
    }

    fn each_one_loops_back_what_it_is_given() {
        for (index, name) in ALL.iter().enumerate() {
            let tx: [u8; 4] = core::array::from_fn(|i| (index * 16 + i) as u8);
            let mut rx = [0; 4];
            controller(name).transceive(&LOOP, None, &tx, &mut rx).unwrap();
            assert_eq!(rx, tx, "{}", name);
        }
    }

    fn much_more_than_a_fifo_goes_through_in_order() {
        // Eight frames is all the FIFOs hold, in the model too.
        let tx: [u8; 1000] = core::array::from_fn(|i| (i as u8).wrapping_mul(31));
        let mut rx = [0; 1000];
        controller("spi_apb").transceive(&LOOP, None, &tx, &mut rx).unwrap();
        assert_eq!(rx, tx);
    }

    fn the_short_side_of_a_transaction_is_made_up() {
        let mut rx = [0xee; 6];
        controller("spi_apb").transceive(&LOOP, None, &[1, 2], &mut rx).unwrap();
        assert_eq!(rx, [1, 2, 0, 0, 0, 0]);
        let mut short = [0; 1];
        controller("spi_apb").transceive(&LOOP, None, &[3, 4, 5], &mut short).unwrap();
        assert_eq!(short, [3]);
    }

    fn a_transaction_leaves_nothing_behind_for_the_next() {
        let mut rx = [0; 1];
        controller("spi_lcd").transceive(&LOOP, None, &[0xaa; 16], &mut rx).unwrap();
        controller("spi_lcd").transceive(&LOOP, None, &[0x55], &mut rx).unwrap();
        assert_eq!(rx, [0x55]);
    }

    fn half_duplex_reads_what_comes_after_the_writing() {
        let mut input = [0xee; 2];
        controller("spi_adc").transfer(&LOOP, None, &[9, 9], &[8, 8, 8], &mut input).unwrap();
        // With a loopback, what's read is the zeros sent to clock it.
        assert_eq!(input, [0, 0]);
    }

    fn its_registers_are_what_was_asked_for() {
        let config = SpiConfig::new(3_000_000).mode(SpiMode::Mode3).loopback();
        controller("spi_shield0").transceive(&config, None, &[0], &mut [0]).unwrap();
        let cr0 = register(shield0_node::REG_ADDR, CR0);
        assert_eq!(cr0 & 0xf, 7, "eight bit frames");
        assert_eq!(cr0 & 0b11 << 6, 0b11 << 6, "both mode bits");
        let (cpsr, scr) = (register(shield0_node::REG_ADDR, CPSR), cr0 >> 8);
        assert_eq!(cpsr * (scr + 1), 10, "25 MHz divided evenly, to 2.5 MHz, the next one down from what was asked");
        assert_eq!(register(shield0_node::REG_ADDR, CR1), SSE | LBM);
        controller("spi_shield0").transceive(&LOOP.mode(SpiMode::Mode1), None, &[0], &mut [0]).unwrap();
        assert_eq!(register(shield0_node::REG_ADDR, CR0) & 0b11 << 6, 0b10 << 6, "only the phase now");
    }

    fn without_a_loopback_nothing_comes_back_from_an_empty_bus() {
        let mut rx = [0xee; 4];
        controller("spi_adc").transceive(&SpiConfig::new(1_000_000), None, &[1, 2, 3, 4], &mut rx).unwrap();
        assert_eq!(rx, [0; 4], "this isn't still looping back");
        assert_eq!(register(hermes_dt::labels::spi_adc::REG_ADDR, CR1) & LBM, 0);
    }

    fn a_clock_it_cannot_reach_is_refused() {
        assert_eq!(controller("spi_adc").transceive(&SpiConfig::new(1), None, &[1], &mut [0]), Err(SpiError::Unsupported));
        assert_eq!(controller("spi_adc").transceive(&SpiConfig::new(0), None, &[1], &mut [0]), Err(SpiError::Unsupported));
    }

    fn on_a_line_shared_for_real_the_one_who_asked_is_told() {
        // These two are behind one OR gate in the machine, which is a shared line nobody here made up.
        assert_eq!(apb_node::IRQ, lcd_node::IRQ);
        let (a, b) = (A_NOTIFIED.load(SeqCst), B_NOTIFIED.load(SeqCst));
        hermes_drivers::spi::pl022::soc_spi_40020000::CONTROLLER.notify_when_room(tell_a, 111);
        wait_for(&A_NOTIFIED, a + 1);
        assert_eq!(ARG_SEEN.load(SeqCst), 111);
        assert_eq!(B_NOTIFIED.load(SeqCst), b);
        hermes_drivers::spi::pl022::soc_spi_40021000::CONTROLLER.notify_when_room(tell_b, 222);
        wait_for(&B_NOTIFIED, b + 1);
        assert_eq!(ARG_SEEN.load(SeqCst), 222);
        assert_eq!(A_NOTIFIED.load(SeqCst), a + 1, "once only: it was asked for once");
        hermes::thread::sleep(5);
        assert_eq!(A_NOTIFIED.load(SeqCst), a + 1);
        assert_eq!(B_NOTIFIED.load(SeqCst), b + 1);
        assert_eq!(hermes::irq::unclaimed_count(apb_node::IRQ), 0, "each interrupt was somebody's");
    }

    fn the_other_shared_line_works_as_well() {
        assert_eq!(shield0_node::IRQ, shield1_node::IRQ);
        assert_ne!(shield0_node::IRQ, apb_node::IRQ);
        let (a, b) = (A_NOTIFIED.load(SeqCst), B_NOTIFIED.load(SeqCst));
        hermes_drivers::spi::pl022::soc_spi_40027000::CONTROLLER.notify_when_room(tell_b, 7);
        wait_for(&B_NOTIFIED, b + 1);
        assert_eq!(A_NOTIFIED.load(SeqCst), a);
    }

}

#[cfg(CONFIG_PM)]
hermes::ktest! {
    fn while_suspended_it_is_off_and_refuses_then_it_comes_back() {
        let device = hermes::device::get("spi_shield1").unwrap();
        let controller = controller("spi_shield1");
        let mut rx = [0];
        controller.transceive(&LOOP, None, &[0x42], &mut rx).unwrap();
        hermes::pm::device::suspend(device).unwrap();
        assert_eq!(register(shield1_node::REG_ADDR, CR1) & SSE, 0, "suspended is off");
        assert_eq!(controller.transceive(&LOOP, None, &[0x42], &mut rx), Err(SpiError::Suspended));
        hermes::pm::device::resume(device).unwrap();
        rx = [0];
        controller.transceive(&LOOP, None, &[0x43], &mut rx).unwrap();
        assert_eq!(rx, [0x43]);
    }
}

hermes::ktest_main!("spi_pl022");
