//! QEMU's model of the ZynqMP's two controllers, with both on one bus. Its model has a loopback
//! mode, unlike that of the SJA1000.
#![no_std]
#![no_main]

/// QEMU's FIFO is of 64 frames.
const FIFO_FRAMES: u32 = 64;
const OVERRUN_AFTER: u32 = FIFO_FRAMES + 1;

const REMOTE_LENS: [u8; 2] = [4, 8];

include!("common.rs");

hermes::ktest! {
    fn in_loopback_a_frame_comes_back_and_nobody_else_hears_it() {
        let filters = on_the_bus();
        static MINE: AtomicU32 = AtomicU32::new(0);
        fn mine(frame: &Frame, _arg: usize) {
            MINE.store(frame.bytes()[3].into(), SeqCst);
        }
        MINE.store(0, SeqCst);
        a().stop().unwrap();
        a().set_mode(Mode::Loopback).unwrap();
        let filter = a().add_rx_filter(Filter::all_extended(), mine, 0).unwrap();
        a().start().unwrap();
        a().send(&Frame::data(Id::Extended(0x1234_5678), &[1, 2, 3, 99]).unwrap()).unwrap();
        for _ in 0..100_000_000u32 {
            if MINE.load(SeqCst) != 0 {
                break;
            }
        }
        assert_eq!(MINE.load(SeqCst), 99);
        b().poll();
        assert_eq!(COUNT.load(SeqCst), 0);
        a().remove_rx_filter(filter).unwrap();
        done(filters);
    }
}

hermes::ktest_main!("can_xlnx");
