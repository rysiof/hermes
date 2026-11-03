//! CAN FD and timestamps on the loopback controller, on every board, with `CONFIG_CAN_FD_MODE` and
//! `CONFIG_CAN_RX_TIMESTAMP`. `loopback.rs` has the same controller without them.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::can::{self, CanError, Filter, Frame, Id, Mode};
use hermes::sync::MsgQueue;
use hermes::time::Timeout;

static RECEIVED: MsgQueue<Frame, 4> = MsgQueue::new();
static SEEN: AtomicU32 = AtomicU32::new(0);

fn on_frame(frame: &Frame, _arg: usize) {
    let _ = RECEIVED.put(*frame, Timeout::NoWait);
    SEEN.store(SEEN.load(SeqCst) + 1, SeqCst);
}

fn can() -> hermes_drivers::can::CanRef {
    can::get("loopback0").expect("it should have started")
}

fn looped(fd: bool) -> hermes::can::FilterId {
    let _ = can().stop();
    while RECEIVED.get(Timeout::NoWait).is_ok() {}
    can().set_mode(Mode::Loopback).unwrap();
    can().set_fd_mode(fd).unwrap();
    let filter = can().add_rx_filter(Filter::all_standard(), on_frame, 0).unwrap();
    can().start().unwrap();
    filter
}

fn next() -> Frame {
    RECEIVED.get(Timeout::NoWait).expect("a frame should have come back")
}

hermes::ktest! {
    fn it_says_what_it_can_do() {
        let capabilities = can().capabilities();
        assert!(capabilities.fd && capabilities.rx_timestamp && capabilities.loopback);
    }

    fn every_length_comes_back_whole_with_its_flags() {
        let filter = looped(true);
        let mut bytes = [0u8; 64];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = at as u8 ^ 0x5a;
        }
        for len in [0usize, 1, 8, 12, 16, 20, 24, 32, 48, 64] {
            let frame = Frame::fd(Id::Standard(0x100), &bytes[..len]).unwrap();
            let switched = frame.with_brs().unwrap();
            can().send(&frame).unwrap();
            can().send(&switched).unwrap();
            let (first, second) = (next(), next());
            assert_eq!(first, frame);
            assert!(first.is_fd() && !first.brs());
            assert_eq!(second, switched);
            assert!(second.brs());
        }
        can().remove_rx_filter(filter).unwrap();
    }

    fn a_frame_that_no_code_can_say_is_refused() {
        assert_eq!(Frame::fd(Id::Standard(1), &[0; 9]), Err(CanError::InvalidFrame));
        assert_eq!(Frame::fd(Id::Standard(1), &[0; 65]), Err(CanError::InvalidFrame));
        assert_eq!(Frame::data(Id::Standard(1), &[0; 12]), Err(CanError::InvalidFrame));
    }

    fn out_of_fd_mode_can_fd_frames_are_refused() {
        let filter = looped(false);
        assert_eq!(
            can().send(&Frame::fd(Id::Standard(1), &[1; 12]).unwrap()),
            Err(CanError::Unsupported)
        );
        can().send(&Frame::data(Id::Standard(1), &[1]).unwrap()).unwrap();
        assert!(!next().is_fd());
        can().remove_rx_filter(filter).unwrap();
    }

    fn the_data_phase_has_a_rate_of_its_own() {
        let _ = can().stop();
        can().set_bitrate(500_000).unwrap();
        can().set_bitrate_data(2_000_000).unwrap();
        let timing = can().data_timing_min().unwrap();
        can().set_timing_data(&timing).unwrap();
        can().start().unwrap();
        assert_eq!(can().set_bitrate_data(2_000_000), Err(CanError::Started));
        assert_eq!(can().set_fd_mode(true), Err(CanError::Started));
    }

    fn a_frame_is_stamped_with_the_kernel_clock_with_no_count_of_its_own() {
        let filter = looped(true);
        let before = hermes::time::now() as u16;
        hermes::time::sleep(5);
        can().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
        let stamp = next().timestamp();
        let after = hermes::time::now() as u16;
        // Between the two, as far along as the count's gone since: a stamp of nothing, or of any other
        // time, is outside that, wrapping or not.
        let since = after.wrapping_sub(before);
        assert!(since < 1000, "{before} {after}");
        assert!(stamp.wrapping_sub(before) >= 5, "{before} {stamp} {after}");
        assert!(stamp.wrapping_sub(before) <= since, "{before} {stamp} {after}");
        can().remove_rx_filter(filter).unwrap();
    }
}

hermes::ktest_main!("can_loopback_fd");
