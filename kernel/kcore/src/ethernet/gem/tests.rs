use super::*;
use crate::ethernet::models::gem::{BASE, Gem as Model, GemRegs, memory};
use crate::ethernet::models::{Bytes, SharedBytes};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec::Vec;

const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const CONFIGURED: [u8; 6] = [0x02, 0x00, 0x00, 0xfe, 0x00, 0x01];

type Driver = Gem<GemRegs, SharedBytes<Model>>;

fn started(extra_queues: usize) -> (Rc<RefCell<Model>>, Driver) {
    let model = Model::new(Some(MAC), extra_queues);
    let driver = Gem::start(GemRegs(model.clone()), memory(&model), CONFIGURED).unwrap();
    (model, driver)
}

fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed))
        .collect()
}

#[test]
fn starting_takes_the_address_it_has_or_else_the_configured_one() {
    let (model, driver) = started(0);
    assert_eq!(driver.mac(), MAC);
    let model = model.borrow();
    assert_ne!(model.reg(NWCTRL) & NWCTRL_RX_ENABLE, 0);
    assert_ne!(model.reg(NWCTRL) & NWCTRL_TX_ENABLE, 0);
    assert_ne!(model.reg(NWCFG) & NWCFG_FCS_REMOVE, 0);
    assert_eq!(model.reg(HASHLO), u32::MAX);
    assert_eq!(model.reg(DMACFG) >> DMACFG_RX_BUFFER_SHIFT & 0xff, (BUFFER / 64) as u32);
    // The MDC divider that reset left is kept.
    assert_eq!(model.reg(NWCFG) & 0x7 << 18, 0x2 << 18);
    let model = Model::new(None, 0);
    let driver = Gem::start(GemRegs(model.clone()), memory(&model), CONFIGURED).unwrap();
    assert_eq!(driver.mac(), CONFIGURED);
    assert_eq!(model.borrow().reg(SPADDR1LO), u32::from_le_bytes([2, 0, 0, 0xfe]));
    assert_eq!(model.borrow().reg(SPADDR1HI), 0x0100);
}

#[test]
fn with_no_address_anywhere_it_does_not_start() {
    let model = Model::new(None, 0);
    let result = Gem::start(GemRegs(model.clone()), memory(&model), [0; 6]);
    assert_eq!(result.err(), Some(StartError::NotResponding));
}

#[test]
fn memory_too_small_misaligned_or_above_4_gib_is_refused() {
    for (base, size) in [(BASE, MEMORY - 1), (BASE + 32, MEMORY), (1 << 32, MEMORY)] {
        let model = Model::new(Some(MAC), 0);
        let bytes = Rc::new(RefCell::new(Bytes::new(base, size)));
        let result = Gem::start(GemRegs(model), SharedBytes(bytes, |b| b, |b| b), MAC);
        assert_eq!(result.err(), Some(StartError::BadMemory), "{base:#x} {size}");
    }
}

#[test]
fn frames_go_out_whole_in_order_and_round_the_ring_many_times() {
    let (model, mut driver) = started(0);
    let mut expected = Vec::new();
    for index in 0..TX_RING * 5 + 3 {
        let length = MIN_FRAME + (index * 101) % (MAX_FRAME - MIN_FRAME + 1);
        let frame = frame(length, index as u8);
        driver.send(&frame).unwrap();
        expected.push(frame);
    }
    assert_eq!(model.borrow().sent, expected);
    assert_eq!(driver.send(&frame(13, 0)), Err(FrameError::BadLength));
    assert_eq!(driver.send(&frame(MAX_FRAME + 1, 0)), Err(FrameError::BadLength));
}

#[test]
fn a_controller_slow_to_send_fills_the_ring_and_nothing_it_has_is_overwritten() {
    let (model, mut driver) = started(0);
    model.borrow_mut().tx_lag = usize::MAX;
    for index in 0..TX_RING - 1 {
        driver.send(&frame(60, index as u8)).unwrap();
    }
    assert_eq!(driver.send(&frame(60, 99)), Err(FrameError::Full));
    model.borrow_mut().tx_lag = 0;
    driver.send(&frame(60, 100)).unwrap_err();
    // Told to look again, it sends all it had, and there's room.
    let control = model.borrow().reg(NWCTRL);
    model.borrow_mut().write(NWCTRL, control | NWCTRL_TX_START);
    driver.send(&frame(60, 101)).unwrap();
    let sent = model.borrow().sent.clone();
    assert_eq!(sent.len(), TX_RING);
    for (index, frame_sent) in sent[..TX_RING - 1].iter().enumerate() {
        assert_eq!(frame_sent, &frame(60, index as u8));
    }
    assert_eq!(sent[TX_RING - 1], frame(60, 101));
}

#[test]
fn frames_come_in_whole_and_in_order_round_the_ring_many_times() {
    let (model, mut driver) = started(0);
    let mut buffer = [0; MAX_FRAME];
    for index in 0..RX_RING * 4 + 7 {
        let length = 60 + (index * 137) % (MAX_FRAME - 60 + 1);
        let frame = frame(length, index as u8);
        assert!(model.borrow_mut().deliver(&frame), "frame {index} found no room");
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got], &frame[..]);
    }
    assert_eq!(driver.receive(&mut buffer), Ok(None));
}

#[test]
fn a_full_ring_that_it_stopped_on_is_taken_up_again_once_there_is_room() {
    let (model, mut driver) = started(0);
    let mut taken = 0;
    while model.borrow_mut().deliver(&frame(80, taken as u8)) {
        taken += 1;
    }
    assert_eq!(taken, RX_RING);
    // It found the next one taken, and won't look at it again by itself.
    assert_ne!(model.borrow().reg(RXSTATUS) & RXSTATUS_BUFFER_NOT_AVAILABLE, 0);
    let mut buffer = [0; MAX_FRAME];
    for index in 0..taken {
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got], &frame(80, index as u8)[..]);
    }
    // Nothing more, and having looked, the driver's told it to look again.
    assert_eq!(driver.receive(&mut buffer), Ok(None));
    assert_eq!(model.borrow().reg(RXSTATUS) & RXSTATUS_BUFFER_NOT_AVAILABLE, 0);
    for index in 0..RX_RING * 2 {
        assert!(
            model.borrow_mut().deliver(&frame(90, index as u8)),
            "frame {index} after the stop"
        );
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got], &frame(90, index as u8)[..]);
    }
}

#[test]
fn short_frames_come_padded_as_the_controller_pads_them_and_long_ones_in_pieces_are_dropped() {
    let (model, mut driver) = started(0);
    model.borrow_mut().deliver(&frame(20, 1));
    model.borrow_mut().deliver_with(&frame(1000, 2), 3);
    model.borrow_mut().deliver(&frame(70, 3));
    let mut buffer = [0; MAX_FRAME];
    let got = driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(got, 60);
    assert_eq!(&buffer[..20], &frame(20, 1)[..]);
    let got = driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(&buffer[..got], &frame(70, 3)[..]);
    assert_eq!(driver.counts().dropped, 3);
}

#[test]
fn a_buffer_too_small_loses_the_frame_and_says_so() {
    let (model, mut driver) = started(0);
    model.borrow_mut().deliver(&frame(600, 1));
    model.borrow_mut().deliver(&frame(60, 2));
    let mut small = [0; 100];
    assert_eq!(driver.receive(&mut small), Err(FrameError::TooSmall));
    assert_eq!(driver.receive(&mut small).unwrap(), Some(60));
}

#[test]
fn queues_past_the_first_are_pointed_at_descriptors_that_have_nothing_and_take_nothing() {
    let (model, mut driver) = started(1);
    driver.send(&frame(60, 1)).unwrap();
    assert_eq!(model.borrow().sent_from_nowhere, 0);
    let pointer = model.borrow().reg(TRANSMIT_Q1_PTR);
    assert_ne!(pointer, 0);
    assert_ne!(model.borrow().reg(RECEIVE_Q1_PTR), 0);
    // With only one queue, the registers past it aren't touched.
    let (model, mut driver) = started(0);
    driver.send(&frame(60, 1)).unwrap();
    assert_eq!(model.borrow().reg(TRANSMIT_Q1_PTR), 0);
}

#[test]
fn its_interrupt_is_for_frames_in_and_reading_it_clears_it() {
    let (model, mut driver) = started(0);
    driver.send(&frame(60, 1)).unwrap();
    // Frames sent aren't asked about.
    assert!(!model.borrow().interrupting());
    model.borrow_mut().deliver(&frame(60, 1));
    assert!(model.borrow().interrupting());
    assert_eq!(take_interrupt(driver.regs()) & ISR_RX_COMPLETE, ISR_RX_COMPLETE);
    assert!(!model.borrow().interrupting());
}

#[test]
fn a_multicast_filter_sets_the_hash_bits_of_its_addresses_and_none_lets_all_in() {
    // Every sixth bit exclusive-ored: the broadcast address's 48 ones cancel out, and the group bit alone is 1.
    assert_eq!(hash_index([0xff; 6]), 0);
    assert_eq!(hash_index([0x01, 0, 0, 0, 0, 0]), 1);
    assert_eq!(
        hash_index([0, 0, 0, 0, 0, 0x80]),
        32,
        "bit 47 is the top of the last six"
    );
    let (model, mut driver) = started(0);
    assert_eq!(model.borrow().reg(HASHLO), u32::MAX);
    driver.set_multicast(Some(&[[0x01, 0, 0, 0, 0, 0], [0x3f, 0, 0, 0, 0, 0x80]]));
    let index = hash_index([0x3f, 0, 0, 0, 0, 0x80]);
    let expected = 1u64 << 1 | 1 << index;
    assert_eq!(model.borrow().reg(HASHLO), expected as u32);
    assert_eq!(model.borrow().reg(HASHHI), (expected >> 32) as u32);
    assert_ne!(model.borrow().reg(NWCFG) & NWCFG_MULTICAST_HASH, 0);
    driver.set_multicast(None);
    assert_eq!(model.borrow().reg(HASHHI), u32::MAX);
}
