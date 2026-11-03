//! What's above a controller, on every board, with no bus. The other tests here are of real devices.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::can::{self, CanError, Filter, Frame, Id, Mode, State};

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

static SEEN: AtomicU32 = AtomicU32::new(0);
static LAST_LEN: AtomicU32 = AtomicU32::new(0);

fn on_frame(frame: &Frame, arg: usize) {
    SEEN.fetch_add(arg as u32, SeqCst);
    LAST_LEN.store(frame.len() as u32, SeqCst);
}

fn can() -> hermes_drivers::can::CanRef {
    can::get("loopback0").expect("it should have started")
}

fn stopped() {
    let _ = can().stop();
    SEEN.store(0, SeqCst);
}

hermes::ktest! {
    fn a_frame_comes_back_to_a_filter_in_loopback_and_only_then() {
        stopped();
        can().set_mode(Mode::Loopback).unwrap();
        let id = can().add_rx_filter(Filter::all_standard(), on_frame, 1).unwrap();
        can().start().unwrap();
        can().send(&Frame::data(Id::Standard(5), &[1, 2, 3]).unwrap()).unwrap();
        assert_eq!(SEEN.load(SeqCst), 1);
        assert_eq!(LAST_LEN.load(SeqCst), 3);

        can().stop().unwrap();
        can().set_mode(Mode::Normal).unwrap();
        can().start().unwrap();
        can().send(&Frame::data(Id::Standard(5), &[]).unwrap()).unwrap();
        assert_eq!(SEEN.load(SeqCst), 1);
        can().remove_rx_filter(id).unwrap();
    }

    fn every_filter_that_matches_gets_it_and_no_other() {
        stopped();
        can().set_mode(Mode::Loopback).unwrap();
        let exact = can().add_rx_filter(Filter::exact(Id::Standard(5)), on_frame, 1).unwrap();
        let masked = can().add_rx_filter(Filter::new(Id::Standard(4), 0x7fe), on_frame, 10).unwrap();
        let other = can().add_rx_filter(Filter::exact(Id::Standard(6)), on_frame, 100).unwrap();
        let extended = can().add_rx_filter(Filter::all_extended(), on_frame, 1000).unwrap();
        can().start().unwrap();
        can().send(&Frame::data(Id::Standard(5), &[]).unwrap()).unwrap();
        assert_eq!(SEEN.load(SeqCst), 11);
        can().remove_rx_filter(masked).unwrap();
        can().send(&Frame::data(Id::Standard(5), &[]).unwrap()).unwrap();
        assert_eq!(SEEN.load(SeqCst), 12);
        can().send(&Frame::data(Id::Extended(5), &[]).unwrap()).unwrap();
        assert_eq!(SEEN.load(SeqCst), 1012);
        for id in [exact, other, extended] {
            can().remove_rx_filter(id).unwrap();
        }
        assert_eq!(can().remove_rx_filter(exact), Err(CanError::NoSuchFilter));
    }

    fn it_says_what_it_is_doing_and_refuses_what_it_cannot() {
        stopped();
        assert_eq!(can().state().unwrap().0, State::Stopped);
        assert_eq!(can().send(&Frame::data(Id::Standard(5), &[]).unwrap()), Err(CanError::Stopped));
        can().start().unwrap();
        assert_eq!(can().state().unwrap().0, State::ErrorActive);
        assert_eq!(can().start(), Err(CanError::Started));
        assert_eq!(can().set_mode(Mode::Normal), Err(CanError::Started));
        assert_eq!(can().set_bitrate(500_000), Err(CanError::Started));
        can().stop().unwrap();
        can().set_bitrate(500_000).unwrap();
        assert_eq!(can().set_bitrate(333_333), Err(CanError::InvalidTiming));
    }

    fn without_the_option_there_is_no_can_fd_and_no_timestamp() {
        stopped();
        assert_eq!(can().set_fd_mode(true), Err(CanError::Unsupported));
        assert_eq!(can().set_bitrate_data(2_000_000), Err(CanError::Unsupported));
        let capabilities = can().capabilities();
        assert!(!capabilities.fd && !capabilities.rx_timestamp);
        can().set_mode(Mode::Loopback).unwrap();
        let id = can().add_rx_filter(Filter::all_standard(), on_frame, 1).unwrap();
        can().start().unwrap();
        assert_eq!(
            can().send(&Frame::fd(Id::Standard(5), &[]).unwrap()),
            Err(CanError::Unsupported)
        );
        assert_eq!(SEEN.load(SeqCst), 0);
        can().remove_rx_filter(id).unwrap();
    }
}

hermes::ktest_main!("can_loopback");
