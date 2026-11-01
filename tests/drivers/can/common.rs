// Two controllers on one QEMU `can-bus`. Whatever gets to the far end has been through QEMU's model of
// each controller and its bus, and only what's asked is sent, as a device can't send to itself there.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::can::{self, CanError, Filter, Frame, Id, Mode, State};
use hermes::irq;
use hermes_arch_api::Arch;
use hermes_drivers::can::CanRef;

fn a() -> CanRef {
    can::get("can0").expect("the machine has this one")
}

fn b() -> CanRef {
    can::get("can1").expect("the machine has this one")
}

const NO_FRAME: Option<Frame> = None;
static mut RECEIVED: [Option<Frame>; 8] = [NO_FRAME; 8];
static COUNT: AtomicU32 = AtomicU32::new(0);
static IN_INTERRUPT: AtomicBool = AtomicBool::new(false);

fn keep(frame: &Frame, _arg: usize) {
    let count = COUNT.load(SeqCst) as usize;
    if count < 8 {
        // SAFETY: only here and in `received`, and that's after all of the handlers of one test have run.
        unsafe { (*core::ptr::addr_of_mut!(RECEIVED))[count] = Some(*frame) };
    }
    if irq::in_isr() {
        IN_INTERRUPT.store(true, SeqCst);
    }
    COUNT.fetch_add(1, SeqCst);
}

fn received(index: usize) -> Frame {
    // SAFETY: as in `keep`.
    unsafe { (*core::ptr::addr_of!(RECEIVED))[index] }.expect("that many should have come")
}

/// Waits for an interrupt to have delivered this many, as a count of looks. Frames are at the far end
/// when `send` returns, in QEMU, so it doesn't take long whatever the host's doing.
fn wait_for(count: u32) {
    for _ in 0..100_000_000u32 {
        if COUNT.load(SeqCst) >= count {
            return;
        }
        core::hint::spin_loop();
    }
    panic!("only {} of {} came", COUNT.load(SeqCst), count);
}

/// Both on the bus, with the far one keeping everything of both kinds.
fn on_the_bus() -> [hermes::can::FilterId; 2] {
    let _ = a().stop();
    let _ = b().stop();
    a().set_mode(Mode::Normal).unwrap();
    b().set_mode(Mode::Normal).unwrap();
    a().set_bitrate(500_000).unwrap();
    b().set_bitrate(500_000).unwrap();
    COUNT.store(0, SeqCst);
    let filters = [
        b().add_rx_filter(Filter::all_standard(), keep, 0).unwrap(),
        b().add_rx_filter(Filter::all_extended(), keep, 0).unwrap(),
    ];
    b().start().unwrap();
    a().start().unwrap();
    filters
}

fn done(filters: [hermes::can::FilterId; 2]) {
    for filter in filters {
        b().remove_rx_filter(filter).unwrap();
    }
}

hermes::ktest! {
    fn each_kind_of_frame_reaches_the_other_node_whole() {
        let filters = on_the_bus();
        let frames = [
            Frame::data(Id::Standard(0x7ff), &[]).unwrap(),
            Frame::data(Id::Standard(0), &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap(),
            Frame::data(Id::Standard(0x123), &[0xa5]).unwrap(),
            Frame::data(Id::Extended(0x1fff_ffff), &[0xff; 8]).unwrap(),
            Frame::data(Id::Extended(0x0123_4567), &[1, 2, 3]).unwrap(),
            Frame::remote(Id::Standard(0x55), REMOTE_LENS[0]).unwrap(),
            Frame::remote(Id::Extended(0x1555_5555), REMOTE_LENS[1]).unwrap(),
        ];
        for (index, frame) in frames.iter().enumerate() {
            a().send(frame).unwrap();
            wait_for(index as u32 + 1);
            assert_eq!(received(index), *frame);
        }
        assert_eq!(COUNT.load(SeqCst), frames.len() as u32);
        done(filters);
    }

    fn it_goes_both_ways() {
        let filters = on_the_bus();
        static BACK: AtomicU32 = AtomicU32::new(0);
        fn count_back(frame: &Frame, _arg: usize) {
            BACK.store(frame.bytes()[0].into(), SeqCst);
        }
        BACK.store(0, SeqCst);
        let filter = a().add_rx_filter(Filter::exact(Id::Standard(0x77)), count_back, 0).unwrap();
        b().send(&Frame::data(Id::Standard(0x77), &[42]).unwrap()).unwrap();
        for _ in 0..100_000_000u32 {
            if BACK.load(SeqCst) != 0 {
                break;
            }
        }
        assert_eq!(BACK.load(SeqCst), 42);
        // A controller doesn't hear itself.
        assert_eq!(COUNT.load(SeqCst), 0);
        a().remove_rx_filter(filter).unwrap();
        done(filters);
    }

    fn it_comes_by_interrupt_with_nobody_asking() {
        let filters = on_the_bus();
        IN_INTERRUPT.store(false, SeqCst);
        // `poll` is only for the sender's own controller: nothing here touches the receiver.
        a().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
        wait_for(1);
        assert!(IN_INTERRUPT.load(SeqCst));
        // Several times, as the line has to have gone down again for a next edge.
        for count in 2..=5 {
            a().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
            wait_for(count);
        }
        done(filters);
    }

    fn a_filter_keeps_only_what_it_says() {
        let _ = a().stop();
        let _ = b().stop();
        COUNT.store(0, SeqCst);
        let exact = b().add_rx_filter(Filter::exact(Id::Standard(0x100)), keep, 0).unwrap();
        let masked = b().add_rx_filter(Filter::new(Id::Extended(0x1000), 0x1fff_f000), keep, 0).unwrap();
        b().start().unwrap();
        a().start().unwrap();
        for frame in [
            Frame::data(Id::Standard(0x101), &[]).unwrap(),
            Frame::data(Id::Extended(0x100), &[]).unwrap(),
            Frame::data(Id::Extended(0x2000), &[]).unwrap(),
            Frame::data(Id::Standard(0x100), &[1]).unwrap(),
            Frame::data(Id::Extended(0x1fff), &[2]).unwrap(),
        ] {
            a().send(&frame).unwrap();
        }
        wait_for(2);
        assert_eq!(received(0).bytes(), &[1]);
        assert_eq!(received(1).bytes(), &[2]);
        assert_eq!(COUNT.load(SeqCst), 2);
        b().remove_rx_filter(exact).unwrap();
        // A frame nothing wants is still taken out of the way of later ones, and goes nowhere.
        a().send(&Frame::data(Id::Standard(0x100), &[]).unwrap()).unwrap();
        b().poll();
        assert_eq!(COUNT.load(SeqCst), 2);
        b().remove_rx_filter(masked).unwrap();
    }

    fn a_stopped_controller_hears_nothing_and_sends_nothing() {
        let filters = on_the_bus();
        b().stop().unwrap();
        assert_eq!(b().state().unwrap().0, State::Stopped);
        a().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
        assert_eq!(b().send(&Frame::data(Id::Standard(1), &[]).unwrap()), Err(CanError::Stopped));
        b().start().unwrap();
        assert_eq!(b().state().unwrap().0, State::ErrorActive);
        b().poll();
        assert_eq!(COUNT.load(SeqCst), 0, "what went by while stopped isn't there later");
        // And it's on the bus again.
        a().send(&Frame::data(Id::Standard(1), &[]).unwrap()).unwrap();
        wait_for(1);
        done(filters);
    }

    fn nothing_changes_while_running() {
        let filters = on_the_bus();
        assert_eq!(a().set_mode(Mode::Normal), Err(CanError::Started));
        assert_eq!(a().set_bitrate(250_000), Err(CanError::Started));
        assert_eq!(a().start(), Err(CanError::Started));
        a().stop().unwrap();
        assert_eq!(a().stop(), Err(CanError::Stopped));
        done(filters);
    }

    fn timing_that_cannot_be_is_refused_before_it_gets_to_the_hardware() {
        let _ = a().stop();
        assert_eq!(a().set_bitrate(333_333), Err(CanError::InvalidTiming));
        let timing = a().timing_max();
        let mut wrong = timing;
        wrong.phase1 += 1;
        assert_eq!(a().set_timing(&wrong), Err(CanError::InvalidTiming));
    }

    fn with_nobody_taking_them_out_frames_are_lost_and_that_is_told() {
        let filters = on_the_bus();
        let before = b().overruns();
        let key = hermes_arch::Cpu::irq_lock();
        for round in 0..OVERRUN_AFTER + 4 {
            a().send(&Frame::data(Id::Standard(5), &[round as u8; 8]).unwrap()).unwrap();
        }
        hermes_arch::Cpu::irq_unlock(key);
        wait_for(FIFO_FRAMES);
        b().poll();
        assert_eq!(COUNT.load(SeqCst), FIFO_FRAMES);
        assert_eq!(b().overruns(), before + 1);
        // Those that it did keep, in order, whole.
        for index in 0..8.min(FIFO_FRAMES as usize) {
            assert_eq!(received(index).bytes(), &[index as u8; 8]);
        }
        // And it's still going.
        a().send(&Frame::data(Id::Standard(5), &[]).unwrap()).unwrap();
        wait_for(FIFO_FRAMES + 1);
        done(filters);
    }

    fn a_handler_can_reply_from_where_it_was_called() {
        let filters = on_the_bus();
        static REPLIED: AtomicU32 = AtomicU32::new(0);
        fn reply(frame: &Frame, _arg: usize) {
            let answer = Frame::data(Id::Standard(0x200), frame.bytes()).unwrap();
            REPLIED.store(if b().send(&answer).is_ok() { 1 } else { 2 }, SeqCst);
        }
        fn got_reply(_frame: &Frame, _arg: usize) {
            REPLIED.fetch_add(10, SeqCst);
        }
        REPLIED.store(0, SeqCst);
        let replier = b().add_rx_filter(Filter::exact(Id::Standard(0x100)), reply, 0).unwrap();
        let listener = a().add_rx_filter(Filter::exact(Id::Standard(0x200)), got_reply, 0).unwrap();
        a().send(&Frame::data(Id::Standard(0x100), &[1]).unwrap()).unwrap();
        for _ in 0..100_000_000u32 {
            if REPLIED.load(SeqCst) == 11 {
                break;
            }
            a().poll();
        }
        assert_eq!(REPLIED.load(SeqCst), 11);
        a().remove_rx_filter(listener).unwrap();
        b().remove_rx_filter(replier).unwrap();
        done(filters);
    }
}
