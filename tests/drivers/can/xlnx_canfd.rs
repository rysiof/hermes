//! QEMU's model of Versal's two CANFD controllers, with both on one bus: what every controller's test
//! does, then CAN FD's frames, data phase and timestamps.
#![no_std]
#![no_main]

/// QEMU's receive FIFO is of 64 frames, as the devicetree says.
const FIFO_FRAMES: u32 = 64;
const OVERRUN_AFTER: u32 = FIFO_FRAMES + 1;

const REMOTE_LENS: [u8; 2] = [4, 8];

include!("common.rs");

/// Both on the bus in FD mode, at 500 kbit/s and then 2 Mbit/s for the data.
fn on_the_bus_fd() -> [hermes::can::FilterId; 2] {
    let _ = a().stop();
    let _ = b().stop();
    for can in [a(), b()] {
        can.set_fd_mode(true).unwrap();
        can.set_bitrate_data(2_000_000).unwrap();
    }
    on_the_bus()
}

fn classic_again() {
    let _ = a().stop();
    let _ = b().stop();
    a().set_fd_mode(false).unwrap();
    b().set_fd_mode(false).unwrap();
}

fn pattern(len: usize, seed: u8) -> [u8; 64] {
    let mut bytes = [0; 64];
    for (at, byte) in bytes[..len].iter_mut().enumerate() {
        *byte = (at as u8).wrapping_mul(37) ^ seed;
    }
    bytes
}

hermes::ktest! {
    fn it_says_it_does_can_fd_and_timestamps() {
        let capabilities = a().capabilities();
        assert!(capabilities.fd && capabilities.rx_timestamp && capabilities.loopback && capabilities.listen_only);
        assert!(a().data_timing_max().is_some());
    }

    fn every_length_of_can_fd_frame_reaches_the_other_node_whole() {
        let filters = on_the_bus_fd();
        let mut index = 0;
        for len in [0usize, 1, 5, 8, 12, 16, 20, 24, 32, 48, 64] {
            for (id, brs) in [(Id::Standard(0x123), false), (Id::Extended(0x1abc_def0), true)] {
                let bytes = pattern(len, index as u8);
                let mut frame = Frame::fd(id, &bytes[..len]).unwrap();
                if brs {
                    frame = frame.with_brs().unwrap();
                }
                COUNT.store(0, SeqCst);
                a().send(&frame).unwrap();
                wait_for(1);
                let got = received(0);
                assert_eq!(got, frame);
                assert!(got.is_fd());
                assert_eq!(got.brs(), brs);
                assert!(!got.esi(), "the sender's error active");
                index += 1;
            }
        }
        done(filters);
        classic_again();
    }

    fn classic_and_can_fd_frames_go_side_by_side() {
        let filters = on_the_bus_fd();
        let classic = Frame::data(Id::Standard(0x10), &[1, 2, 3]).unwrap();
        let fd = Frame::fd(Id::Standard(0x10), &[4; 12]).unwrap();
        a().send(&classic).unwrap();
        a().send(&fd).unwrap();
        wait_for(2);
        assert_eq!(received(0), classic);
        assert!(!received(0).is_fd());
        assert_eq!(received(1), fd);
        done(filters);
        classic_again();
    }

    fn without_fd_mode_can_fd_frames_are_neither_sent_nor_kept() {
        let filters = on_the_bus_fd();
        // The receiver only does classic frames.
        b().stop().unwrap();
        b().set_fd_mode(false).unwrap();
        b().start().unwrap();
        a().send(&Frame::fd(Id::Standard(1), &[1; 16]).unwrap()).unwrap();
        a().send(&Frame::data(Id::Standard(2), &[2]).unwrap()).unwrap();
        wait_for(1);
        b().poll();
        assert_eq!(COUNT.load(SeqCst), 1);
        assert_eq!(received(0).id(), Id::Standard(2));
        assert_eq!(
            b().send(&Frame::fd(Id::Standard(1), &[]).unwrap()),
            Err(CanError::Unsupported)
        );
        done(filters);
        classic_again();
    }

    fn the_data_phase_is_set_only_while_stopped_and_only_to_what_can_be() {
        let _ = a().stop();
        a().set_bitrate_data(1_000_000).unwrap();
        a().set_bitrate_data(2_000_000).unwrap();
        // 24 MHz comes to no whole number of quanta at 5 Mbit/s.
        assert_eq!(a().set_bitrate_data(5_000_000), Err(CanError::InvalidTiming));
        let mut wrong = a().data_timing_max().unwrap();
        wrong.phase2 += 1;
        assert_eq!(a().set_timing_data(&wrong), Err(CanError::InvalidTiming));
        a().start().unwrap();
        assert_eq!(a().set_bitrate_data(1_000_000), Err(CanError::Started));
        assert_eq!(a().set_fd_mode(true), Err(CanError::Started));
        a().stop().unwrap();
    }

    fn can_fd_in_loopback_comes_back_to_itself_alone() {
        let filters = on_the_bus_fd();
        static MINE: AtomicU32 = AtomicU32::new(0);
        fn mine(frame: &Frame, _arg: usize) {
            MINE.store(frame.len() as u32 + if frame.brs() { 1000 } else { 0 }, SeqCst);
        }
        MINE.store(0, SeqCst);
        a().stop().unwrap();
        a().set_mode(Mode::Loopback).unwrap();
        let filter = a().add_rx_filter(Filter::all_standard(), mine, 0).unwrap();
        a().start().unwrap();
        a().send(&Frame::fd(Id::Standard(0x42), &[7; 48]).unwrap().with_brs().unwrap()).unwrap();
        for _ in 0..100_000_000u32 {
            if MINE.load(SeqCst) != 0 {
                break;
            }
        }
        assert_eq!(MINE.load(SeqCst), 1048);
        b().poll();
        assert_eq!(COUNT.load(SeqCst), 0);
        a().remove_rx_filter(filter).unwrap();
        a().stop().unwrap();
        a().set_mode(Mode::Normal).unwrap();
        done(filters);
        classic_again();
    }

    fn frames_say_when_they_came_by_the_controllers_count() {
        let filters = on_the_bus();
        // QEMU's count is of its reference clock, at 24 MHz, and wraps every 2.7 ms: a millisecond's
        // wait is about 24,000 of it. The host can hold QEMU up for longer than the count can say, so
        // a pair whose sends the kernel's clock saw more than 2 ms apart is tried again.
        for attempt in 1.. {
            COUNT.store(0, SeqCst);
            let sent = hermes::time::now();
            a().send(&Frame::data(Id::Standard(1), &[1]).unwrap()).unwrap();
            wait_for(1);
            let edge = hermes::time::now();
            while hermes::time::now() == edge {}
            let start = hermes::time::now();
            while hermes::time::now() - start < hermes::time::millis_to_ticks(1) {}
            a().send(&Frame::data(Id::Standard(1), &[2]).unwrap()).unwrap();
            wait_for(2);
            let took = hermes::time::now() - sent;
            if took > hermes::time::millis_to_ticks(2) && attempt < 10 {
                continue;
            }
            let first = received(0).timestamp();
            let second = received(1).timestamp();
            let between = second.wrapping_sub(first);
            assert!((4_000..=60_000).contains(&between), "{first} then {second}, on try {attempt}");
            break;
        }
        done(filters);
    }

    fn a_model_bus_has_no_errors_to_count() {
        let filters = on_the_bus();
        for _ in 0..10 {
            a().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
        }
        wait_for(10);
        let (state, counts) = a().state().unwrap();
        assert_eq!(state, State::ErrorActive);
        assert_eq!((counts.tx, counts.rx), (0, 0));
        done(filters);
    }
}

hermes::ktest_main!("can_xlnx_canfd");
