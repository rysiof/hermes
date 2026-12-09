use super::*;
use crate::ethernet::models::intel::{BASE, Nic, NicRegs, memory};
use crate::ethernet::models::{Bytes, SharedBytes};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

type Driver = Intel<NicRegs, SharedBytes<Nic>>;

fn started(part: Part) -> (Rc<RefCell<Nic>>, Driver) {
    let nic = Nic::new(part, MAC);
    let mut driver = Intel::start(NicRegs(nic.clone()), memory(&nic), part, InterruptMode::Msi).unwrap();
    // Until autonegotiation's done, nothing comes in.
    assert!((0..10).any(|_| driver.link_up()));
    (nic, driver)
}

fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

const PARTS: [Part; 3] = [Part::I82540, Part::I82574, Part::I82576];

#[test]
fn starting_resets_it_and_finds_its_address_where_reset_left_it() {
    for part in PARTS {
        let (nic, driver) = started(part);
        assert_eq!(nic.borrow().resets, 1, "{part:?}");
        assert_eq!(driver.mac(), MAC);
        let nic = nic.borrow();
        assert_ne!(nic.reg(RCTL) & RCTL_EN, 0);
        assert_ne!(nic.reg(TCTL) & TCTL_EN, 0);
        assert_ne!(nic.reg(CTRL) & CTRL_SLU, 0);
        assert_eq!(nic.reg(IMS), INTERRUPTS);
        // Its own address, valid, so it takes frames to it.
        assert_ne!(nic.reg(RAH0) & RAH_AV, 0);
        assert_eq!(nic.reg(part.rx_queue() + DT), (RX_RING - 1) as u32);
    }
}

#[test]
fn with_nothing_in_receive_address_0_the_address_comes_from_the_eeprom() {
    for part in PARTS {
        let nic = Nic::new(part, MAC);
        nic.borrow_mut().empty_ral = true;
        let driver = Intel::start(NicRegs(nic.clone()), memory(&nic), part, InterruptMode::None).unwrap();
        assert_eq!(driver.mac(), MAC);
        // And it's put there, so that frames to it are taken.
        let nic = nic.borrow();
        assert_eq!(nic.reg(RAL0), u32::from_le_bytes([MAC[0], MAC[1], MAC[2], MAC[3]]));
        assert_eq!(nic.reg(RAH0), u32::from_le_bytes([MAC[4], MAC[5], 0, 0]) | RAH_AV);
    }
}

#[test]
fn an_address_that_cannot_be_a_stations_is_not_taken() {
    let nic = Nic::new(Part::I82574, [0x01, 0, 0, 0, 0, 1]);
    let result = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82574, InterruptMode::None);
    assert_eq!(result.err(), Some(StartError::NotResponding));
    let nic = Nic::new(Part::I82574, [0; 6]);
    let result = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82574, InterruptMode::None);
    assert_eq!(result.err(), Some(StartError::NotResponding));
}

#[test]
fn a_controller_that_never_comes_out_of_reset_is_given_up_on() {
    let nic = Nic::new(Part::I82576, MAC);
    nic.borrow_mut().stuck_in_reset = true;
    let result = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82576, InterruptMode::None);
    assert_eq!(result.err(), Some(StartError::NotResponding));
}

#[test]
fn memory_that_is_too_small_or_misaligned_is_refused() {
    let nic = Nic::new(Part::I82574, MAC);
    let small = Rc::new(RefCell::new(Bytes::new(BASE, MEMORY - 1)));
    let result = Intel::start(
        NicRegs(nic.clone()),
        SharedBytes(small, |b| b, |b| b),
        Part::I82574,
        InterruptMode::None,
    );
    assert_eq!(result.err(), Some(StartError::BadMemory));
    let crooked = Rc::new(RefCell::new(Bytes::new(BASE + 64, MEMORY)));
    let result = Intel::start(
        NicRegs(nic),
        SharedBytes(crooked, |b| b, |b| b),
        Part::I82574,
        InterruptMode::None,
    );
    assert_eq!(result.err(), Some(StartError::BadMemory));
}

#[test]
fn msi_x_on_the_82574_maps_every_cause_to_vector_0_and_asks_for_the_queues_causes() {
    let nic = Nic::new(Part::I82574, MAC);
    let _driver = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82574, InterruptMode::MsiX).unwrap();
    assert_eq!(nic.borrow().reg(IVAR), IVAR_ALL_TO_VECTOR_0);
    assert_eq!(nic.borrow().reg(IMS), INTERRUPTS_MSIX);
    // The 82576 in its default mode sends everything to vector 0 by itself.
    let nic = Nic::new(Part::I82576, MAC);
    let _driver = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82576, InterruptMode::MsiX).unwrap();
    assert_eq!(nic.borrow().reg(IVAR), 0);
    assert_eq!(nic.borrow().reg(IMS), INTERRUPTS);
    // And polling asks for nothing.
    let nic = Nic::new(Part::I82576, MAC);
    let _driver = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82576, InterruptMode::None).unwrap();
    assert_eq!(nic.borrow().reg(IMS), 0);
}

#[test]
fn frames_go_out_whole_in_order_and_round_the_ring_many_times() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        let mut expected = Vec::new();
        for index in 0..TX_RING * 5 + 3 {
            let length = MIN_FRAME + (index * 97) % (MAX_FRAME - MIN_FRAME + 1);
            let frame = frame(length, index as u8);
            driver.send(&frame).unwrap();
            expected.push(frame);
        }
        let nic = nic.borrow();
        assert_eq!(nic.sent, expected, "{part:?}");
        // Each asked for its checksum and to be reported done, and is the end of its frame.
        for command in &nic.commands {
            match part {
                Part::I82540 | Part::I82574 => assert_eq!(command >> 24 & 0x0b, 0x0b),
                Part::I82576 => assert_eq!(command & 0x2b30_0000, 0x2b30_0000),
            }
            assert_eq!(
                command & ADV_MAC_TSTAMP & if part == Part::I82576 { u32::MAX } else { 0 },
                0
            );
        }
        assert_eq!(driver.counts().sent as usize, expected.len());
    }
}

#[test]
fn frames_of_lengths_ethernet_does_not_have_are_refused() {
    let (nic, mut driver) = started(Part::I82574);
    assert_eq!(driver.send(&frame(MIN_FRAME - 1, 0)), Err(FrameError::BadLength));
    assert_eq!(driver.send(&frame(MAX_FRAME + 1, 0)), Err(FrameError::BadLength));
    assert!(nic.borrow().sent.is_empty());
    driver.send(&frame(MIN_FRAME, 0)).unwrap();
    driver.send(&frame(MAX_FRAME, 0)).unwrap();
}

#[test]
fn a_controller_slow_to_send_fills_the_ring_and_then_it_takes_more_once_it_catches_up() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        nic.borrow_mut().tx_lag = usize::MAX;
        for index in 0..TX_RING - 1 {
            driver.send(&frame(60, index as u8)).unwrap();
        }
        // The last descriptor is never used, so the head meeting the tail only ever means empty.
        assert_eq!(driver.send(&frame(60, 99)), Err(FrameError::Full), "{part:?}");
        assert!(nic.borrow().sent.is_empty());
        nic.borrow_mut().catch_up();
        nic.borrow_mut().tx_lag = 0;
        driver.send(&frame(60, 100)).unwrap();
        let nic = nic.borrow();
        assert_eq!(nic.sent.len(), TX_RING);
        assert_eq!(nic.sent.last().unwrap(), &frame(60, 100));
    }
}

#[test]
fn a_descriptor_is_only_reused_once_the_controller_says_it_is_done_with_it() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        // As far behind as it can be without the ring ever being full.
        nic.borrow_mut().tx_lag = TX_RING - 2;
        for index in 0..200 {
            driver.send(&frame(100, index as u8)).unwrap();
        }
        nic.borrow_mut().catch_up();
        let sent = nic.borrow().sent.clone();
        assert_eq!(sent.len(), 200);
        for (index, frame_sent) in sent.iter().enumerate() {
            assert_eq!(
                frame_sent,
                &frame(100, index as u8),
                "{part:?}: frame {index} was overwritten before it went"
            );
        }
    }
}

#[test]
fn frames_come_in_whole_and_in_order_round_the_ring_many_times() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        let mut buffer = [0; MAX_FRAME];
        for index in 0..RX_RING * 4 + 5 {
            let length = MIN_FRAME + (index * 131) % (MAX_FRAME - MIN_FRAME + 1);
            let frame = frame(length, index as u8);
            assert!(
                nic.borrow_mut().deliver(&frame),
                "{part:?}: frame {index} found no room"
            );
            let got = driver.receive(&mut buffer).unwrap().unwrap();
            assert_eq!(got.length, length);
            assert_eq!(&buffer[..length], &frame[..]);
            assert_eq!(got.timestamp, None);
        }
        assert_eq!(driver.receive(&mut buffer), Ok(None));
    }
}

#[test]
fn a_ring_left_unread_fills_and_loses_what_comes_after_and_then_takes_more() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        let mut taken = 0;
        while nic.borrow_mut().deliver(&frame(64, taken as u8)) {
            taken += 1;
        }
        // One descriptor is always the driver's.
        assert_eq!(taken, RX_RING - 1, "{part:?}");
        assert_ne!(nic.borrow().reg(ICR) & ICR_RXO, 0);
        let mut buffer = [0; MAX_FRAME];
        for index in 0..taken {
            let got = driver.receive(&mut buffer).unwrap().unwrap();
            assert_eq!(&buffer[..got.length], &frame(64, index as u8)[..]);
        }
        assert_eq!(driver.receive(&mut buffer), Ok(None));
        assert!(nic.borrow_mut().deliver(&frame(64, 200)));
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got.length], &frame(64, 200)[..]);
    }
}

#[test]
fn frames_with_errors_or_in_pieces_are_dropped_and_the_next_is_taken() {
    for part in PARTS {
        let (nic, mut driver) = started(part);
        let crc_error = match part {
            Part::I82540 | Part::I82574 => 0x01,
            Part::I82576 => 0x0100_0000,
        };
        // A checksum it checked being wrong isn't the frame being bad, and it goes up.
        let checksum_error = match part {
            Part::I82540 | Part::I82574 => 0x40,
            Part::I82576 => 0x4000_0000,
        };
        nic.borrow_mut().deliver_with(&frame(300, 1), 1, crc_error);
        nic.borrow_mut().deliver_with(&frame(600, 2), 2, 0);
        nic.borrow_mut().deliver_with(&frame(70, 3), 1, checksum_error);
        nic.borrow_mut().deliver(&frame(80, 4));
        let mut buffer = [0; MAX_FRAME];
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got.length], &frame(70, 3)[..], "{part:?}");
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got.length], &frame(80, 4)[..]);
        // The bad one, and both pieces of the other.
        assert_eq!(driver.counts().dropped, 3);
        assert_eq!(driver.receive(&mut buffer), Ok(None));
        // And every descriptor's been given back.
        for index in 0..RX_RING - 1 {
            assert!(
                nic.borrow_mut().deliver(&frame(64, index as u8)),
                "descriptor {index} wasn't given back"
            );
        }
    }
}

#[test]
fn a_buffer_too_small_for_a_frame_loses_it_and_says_so() {
    let (nic, mut driver) = started(Part::I82574);
    nic.borrow_mut().deliver(&frame(500, 1));
    nic.borrow_mut().deliver(&frame(60, 2));
    let mut small = [0; 100];
    assert_eq!(driver.receive(&mut small), Err(FrameError::TooSmall));
    let got = driver.receive(&mut small).unwrap().unwrap();
    assert_eq!(&small[..got.length], &frame(60, 2)[..]);
}

#[test]
fn descriptors_are_written_before_the_tail_says_to_look_at_them() {
    let (nic, mut driver) = started(Part::I82574);
    let before = nic.borrow().memory.barriers.get();
    driver.send(&frame(60, 0)).unwrap();
    assert!(nic.borrow().memory.barriers.get() > before);
    nic.borrow_mut().deliver(&frame(60, 0));
    let before = nic.borrow().memory.barriers.get();
    let mut buffer = [0; MAX_FRAME];
    driver.receive(&mut buffer).unwrap().unwrap();
    // Once to read the rest after the done bit, and once to give it back.
    assert!(nic.borrow().memory.barriers.get() >= before + 2);
}

#[test]
fn an_interrupt_is_raised_for_frames_in_and_reading_its_causes_clears_them() {
    let (nic, mut driver) = started(Part::I82574);
    assert!(!nic.borrow().interrupting());
    nic.borrow_mut().deliver(&frame(60, 0));
    assert!(nic.borrow().interrupting());
    let causes = take_interrupt(driver.regs());
    assert!(means_receive(causes));
    assert!(!nic.borrow().interrupting());
    // Frames sent raise a cause that isn't asked for, and doesn't interrupt: on a shared line, someone else's.
    for part in PARTS {
        let (nic, mut driver) = started(part);
        let _ = take_interrupt(driver.regs());
        driver.send(&frame(60, 0)).unwrap();
        assert!(!nic.borrow().interrupting());
        assert_ne!(nic.borrow().reg(ICR) & ICR_TXDW, 0);
        assert_eq!(take_interrupt(driver.regs()), 0, "{part:?}");
    }
    assert!(!means_receive(ICR_TXDW | ICR_LSC));
}

#[test]
fn the_82576s_link_comes_up_once_autonegotiation_is_restarted_and_the_82574s_is_left_alone() {
    let (nic, mut driver) = started(Part::I82576);
    assert_eq!(nic.borrow().phy[0] & PHY_AUTONEGOTIATE, PHY_AUTONEGOTIATE);
    assert!((0..10).any(|_| driver.link_up()));
    let (nic, mut driver) = started(Part::I82574);
    assert!(driver.link_up());
    assert_eq!(nic.borrow().phy[0], 0x1140);
}

#[test]
fn a_phy_that_does_not_answer_fails_the_start_of_one_that_needs_it() {
    let nic = Nic::new(Part::I82576, MAC);
    nic.borrow_mut().phy_dead = true;
    let result = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82576, InterruptMode::None);
    assert_eq!(result.err(), Some(StartError::NotResponding));
}

#[test]
fn the_link_is_what_the_status_register_says() {
    let (nic, mut driver) = started(Part::I82576);
    assert!((0..10).any(|_| driver.link_up()));
    nic.borrow_mut().regs.insert(STATUS, 0);
    assert!(!driver.link_up());
    // And nothing comes in with the link down.
    assert!(!nic.borrow_mut().deliver(&frame(60, 0)));
}

/// A gPTP message on Ethernet as the part sees it: transportSpecific 1, messageType `kind`, version 2.
fn ptp_frame(kind: u8, sequence: u16) -> Vec<u8> {
    let mut frame = vec![0u8; 14 + 44];
    frame[..6].copy_from_slice(&[0x01, 0x80, 0xc2, 0, 0, 0x0e]);
    frame[6..12].copy_from_slice(&MAC);
    frame[12..14].copy_from_slice(&0x88f7u16.to_be_bytes());
    frame[14] = 0x10 | kind;
    frame[15] = 2;
    frame[14 + 30..14 + 32].copy_from_slice(&sequence.to_be_bytes());
    frame
}

#[test]
fn the_82576_timestamps_one_kind_of_ptp_message_on_arrival_and_each_is_read_once() {
    let (nic, mut driver) = started(Part::I82576);
    nic.borrow_mut().write(TIMINCA, TIMINCA_NOMINAL);
    driver.enable_timestamps(0x88f7, 0x10);
    let mut buffer = [0; MAX_FRAME];

    nic.borrow_mut().now = 1_000;
    nic.borrow_mut().deliver(&ptp_frame(0, 1));
    let got = driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(got.timestamp, Some(1_000 << SYSTIM_SHIFT));

    // A Pdelay_Req isn't the kind asked for, and isn't stamped.
    nic.borrow_mut().now = 2_000;
    nic.borrow_mut().deliver(&ptp_frame(2, 2));
    assert_eq!(driver.receive(&mut buffer).unwrap().unwrap().timestamp, None);

    // Once read, the next is latched: two in a row each get their own.
    nic.borrow_mut().now = 3_000;
    nic.borrow_mut().deliver(&ptp_frame(0, 3));
    nic.borrow_mut().now = 3_500;
    nic.borrow_mut().deliver(&ptp_frame(0, 4));
    assert_eq!(
        driver.receive(&mut buffer).unwrap().unwrap().timestamp,
        Some(3_000 << SYSTIM_SHIFT)
    );
    // The second came while the first was still latched, so the part had nowhere to put it.
    assert_eq!(driver.receive(&mut buffer).unwrap().unwrap().timestamp, None);
    nic.borrow_mut().now = 4_000;
    nic.borrow_mut().deliver(&ptp_frame(0, 5));
    assert_eq!(
        driver.receive(&mut buffer).unwrap().unwrap().timestamp,
        Some(4_000 << SYSTIM_SHIFT)
    );

    // Another kind can be asked for instead.
    driver.set_rx_stamp_kind(0x13);
    nic.borrow_mut().now = 5_000;
    nic.borrow_mut().deliver(&ptp_frame(3, 6));
    assert_eq!(
        driver.receive(&mut buffer).unwrap().unwrap().timestamp,
        Some(5_000 << SYSTIM_SHIFT)
    );
    assert_eq!(nic.borrow().rx_stamps, 4);
}

#[test]
fn the_82576_timestamps_a_frame_sent_when_asked_and_a_stale_one_is_cleared_first() {
    let (nic, mut driver) = started(Part::I82576);
    nic.borrow_mut().write(TIMINCA, TIMINCA_NOMINAL);
    // Nothing's latched without being turned on.
    driver.send_stamped(&ptp_frame(0, 1)).unwrap();
    assert_eq!(driver.take_tx_stamp(3), None);
    driver.enable_timestamps(0x88f7, 0x10);
    nic.borrow_mut().now = 7_777;
    driver.send_stamped(&ptp_frame(0, 2)).unwrap();
    assert_eq!(driver.take_tx_stamp(3), Some(7_777 << SYSTIM_SHIFT));
    // Each is read once.
    assert_eq!(driver.take_tx_stamp(3), None);
    // A frame not asking for one leaves the latch alone.
    driver.send(&ptp_frame(0, 3)).unwrap();
    assert_eq!(nic.borrow().tx_stamps, 1);
    // One latched and never read would keep the next from being: it's cleared before sending.
    nic.borrow_mut().now = 8_000;
    driver.send_stamped(&ptp_frame(0, 4)).unwrap();
    nic.borrow_mut().now = 9_000;
    driver.send_stamped(&ptp_frame(0, 5)).unwrap();
    assert_eq!(driver.take_tx_stamp(3), Some(9_000 << SYSTIM_SHIFT));
    let commands = nic.borrow().commands.clone();
    assert_eq!(commands.iter().filter(|c| *c & ADV_MAC_TSTAMP != 0).count(), 4);
}

#[test]
fn the_82540_reads_its_eeprom_by_its_own_eerd_layout() {
    // Done in bit 4 and the address from bit 8, where the later parts have bit 1 and bit 2.
    assert_eq!(Part::I82540.eerd(2), (2 << 8 | EERD_START, 1 << 4));
    assert_eq!(Part::I82574.eerd(2), (2 << 2 | EERD_START, 1 << 1));
    let nic = Nic::new(Part::I82540, MAC);
    nic.borrow_mut().empty_ral = true;
    nic.borrow_mut().eeprom[1] = 0xbeef;
    assert_eq!(eeprom_word(&mut NicRegs(nic.clone()), Part::I82540, 1), Some(0xbeef));
    assert_eq!(
        eeprom_word(&mut NicRegs(nic.clone()), Part::I82540, 2),
        Some(nic.borrow().eeprom[2])
    );
}

#[test]
fn the_82540_has_no_clock_and_its_link_is_left_alone() {
    assert!(!Part::I82540.has_systim());
    assert!(!Part::I82540.has_timestamps());
    assert!(Part::I82574.has_systim());
    assert_eq!(Part::I82540.device_id(), 0x100e);
    let (nic, mut driver) = started(Part::I82540);
    assert!(driver.link_up());
    assert_eq!(nic.borrow().phy[0], 0x1140);
    // MSI-X asked for on a part without it maps nothing.
    let nic = Nic::new(Part::I82540, MAC);
    let _driver = Intel::start(NicRegs(nic.clone()), memory(&nic), Part::I82540, InterruptMode::MsiX).unwrap();
    assert_eq!(nic.borrow().reg(IVAR), 0);
    assert_eq!(nic.borrow().reg(IMS), INTERRUPTS);
}

#[test]
fn the_82574_asks_for_no_timestamps_as_it_has_none() {
    let (nic, mut driver) = started(Part::I82574);
    driver.enable_timestamps(0x88f7, 0x10);
    assert_eq!(nic.borrow().reg(TSYNCTXCTL), 0);
    driver.send_stamped(&frame(60, 0)).unwrap();
    assert_eq!(driver.take_tx_stamp(3), None);
    assert_eq!(nic.borrow().commands[0] >> 24 & 0x0b, 0x0b);
}

#[test]
fn systim_counts_wraps_and_takes_a_stamp_from_just_before_one_as_before_it() {
    let mut systim = Systim::new();
    let period = 1i64 << (64 - SYSTIM_SHIFT);
    assert_eq!(systim.read(5 << SYSTIM_SHIFT), 5);
    // Read every so often, as anything using it does: far more often than it wraps.
    for third in 1..3u64 {
        let raw = third * (u64::MAX / 3);
        assert_eq!(systim.read(raw), (raw >> SYSTIM_SHIFT) as i64);
    }
    let near_end = u64::MAX - (10 << SYSTIM_SHIFT);
    assert_eq!(systim.read(near_end), (near_end >> SYSTIM_SHIFT) as i64);
    // Wrapped.
    assert_eq!(systim.read(3 << SYSTIM_SHIFT), period + 3);
    // A stamp latched before the wrap, read after it, is before it.
    assert_eq!(systim.nanos_near(near_end), (near_end >> SYSTIM_SHIFT) as i64);
    assert_eq!(systim.nanos_near(4 << SYSTIM_SHIFT), period + 4);
    // And a stamp from just after a wrap, read before it, is after it.
    systim.read(near_end);
    assert_eq!(systim.nanos_near(1 << SYSTIM_SHIFT), period + 1);
    assert_eq!(systim.read(0), period);
}

#[test]
fn systim_is_set_and_stepped_by_an_offset_of_its_own() {
    let mut systim = Systim::new();
    let nanos = systim.read(1_000 << SYSTIM_SHIFT);
    assert_eq!(systim.time(nanos), 1_000);
    systim.set(nanos, 1_700_000_000_000_000_000);
    assert_eq!(systim.time(nanos), 1_700_000_000_000_000_000);
    assert_eq!(systim.time(nanos + 5), 1_700_000_000_000_000_005);
    systim.step(-20);
    assert_eq!(systim.time(nanos + 5), 1_700_000_000_000_000_000 - 15);
}

#[test]
fn rates_become_timinca_to_the_nearest_step_and_past_the_limit_are_refused() {
    assert_eq!(Systim::timinca(0), Some(TIMINCA_NOMINAL));
    // One step of INCVALUE is 2^-23, which is 7812.5 scaled ppm: half of that rounds up.
    assert_eq!(Systim::timinca(3907), Some(TIMINCA_NOMINAL + 1));
    assert_eq!(Systim::timinca(3906), Some(TIMINCA_NOMINAL));
    assert_eq!(Systim::timinca(-3907), Some(TIMINCA_NOMINAL - 1));
    assert_eq!(Systim::timinca(-3906), Some(TIMINCA_NOMINAL));
    // 150 ppm.
    let incvalue = Systim::timinca(150 * SCALED_PPM_ONE).unwrap() & 0xff_ffff;
    assert_eq!(incvalue, INCVALUE_NOMINAL + 1258);
    assert_eq!(Systim::timinca(MAX_SCALED_PPM).map(|t| t >> 24), Some(1));
    assert_eq!(Systim::timinca(MAX_SCALED_PPM + 1), None);
    assert_eq!(Systim::timinca(-MAX_SCALED_PPM - 1), None);
}

fn read_systim(nic: &Rc<RefCell<Nic>>) -> u64 {
    let low = nic.borrow_mut().read(SYSTIML);
    let high = nic.borrow_mut().read(SYSTIMH);
    u64::from(high) << 32 | u64::from(low)
}

#[test]
fn a_rate_set_in_timinca_is_what_systim_then_runs_at_but_qemu_moves_it_the_wrong_way_on_the_change() {
    let (nic, _driver) = started(Part::I82576);
    nic.borrow_mut().write(TIMINCA, TIMINCA_NOMINAL);
    nic.borrow_mut().now = 1_000_000_000;
    let before = (read_systim(&nic) >> SYSTIM_SHIFT) as i64;
    assert_eq!(before, 1_000_000_000);
    let slower = Systim::timinca(-150 * SCALED_PPM_ONE).unwrap();
    nic.borrow_mut().write(TIMINCA, slower);
    // QEMU's e1000x_set_timinca adds to its offset what it should take away, so SYSTIM jumps by twice the
    // change of rate times the whole of its virtual time so far: here 2 x -150 ppm x 1 s, to within a step.
    let jumped = (read_systim(&nic) >> SYSTIM_SHIFT) as i64;
    assert!((jumped - before + 300_000).abs() < 300, "{}", jumped - before);
    // From there it runs at the rate asked for.
    nic.borrow_mut().now = 2_000_000_000;
    let elapsed = (read_systim(&nic) >> SYSTIM_SHIFT) as i64 - jumped;
    assert!((elapsed - 999_850_000).abs() < 200, "{elapsed}");
}

#[test]
fn a_jump_of_systim_on_a_rate_change_is_taken_out_of_the_time_by_reads_around_it() {
    let (nic, _driver) = started(Part::I82576);
    nic.borrow_mut().write(TIMINCA, TIMINCA_NOMINAL);
    let mut systim = Systim::new();
    systim.set(0, 5_000_000_000);
    nic.borrow_mut().now = 40_000_000_000;
    let tick = |nic: &Rc<RefCell<Nic>>| {
        nic.borrow_mut().now += 120;
    };
    let before = systim.read(read_systim(&nic));
    let time_before = systim.time(before);
    tick(&nic);
    nic.borrow_mut()
        .write(TIMINCA, Systim::timinca(80 * SCALED_PPM_ONE).unwrap());
    tick(&nic);
    let after = systim.read(read_systim(&nic));
    tick(&nic);
    tick(&nic);
    let again_raw = read_systim(&nic);
    let again = systim.read(again_raw);
    // 2 x 80 ppm x 40 s of it.
    assert!((after - before - 6_400_000).abs() < 1_000, "{}", after - before);
    systim.take_out_jump(before, after, again);
    // The counter carries on from where it was: what's left is how long the reads took, and the error in
    // guessing that from their spacing.
    let counter_again = systim.read(again_raw);
    assert!((counter_again - before - 480).abs() < 300, "{}", counter_again - before);
    assert!((systim.time(counter_again) - time_before - 480).abs() < 300);
    // And on from there at the new rate.
    nic.borrow_mut().now += 1_000_000_000;
    let later = systim.read(read_systim(&nic));
    assert!(
        (later - counter_again - 1_000_080_000).abs() < 300,
        "{}",
        later - counter_again
    );
}

#[test]
fn scaled_ppm_converts_as_zephyrs_does() {
    assert_eq!(scaled_ppm_to_ppb(SCALED_PPM_ONE), 1000);
    assert_eq!(scaled_ppm_to_ppb(-SCALED_PPM_ONE), -1000);
    assert_eq!(scaled_ppm_to_ppb(66), 1);
    assert_eq!(scaled_ppm_to_ppb(65), 1);
    assert_eq!(scaled_ppm_to_ppb(32), 0);
    assert_eq!(scaled_ppm_to_ppb(33), 1);
    assert_eq!(scaled_ppm_to_ppb(-33), -1);
    assert_eq!(ppb_to_scaled_ppm(1000.0), SCALED_PPM_ONE);
    assert_eq!(ppb_to_scaled_ppm(-150_000.0), -150 * SCALED_PPM_ONE);
    assert_eq!(ratio_to_scaled_ppm(1.0), 0);
    assert_eq!(ratio_to_scaled_ppm(1.0 + 150e-6), 150 * SCALED_PPM_ONE);
    for scaled in [-1_000_000i64, -12345, -1, 0, 1, 7, 4096, 65536, 9_999_999] {
        let ppb = scaled_ppm_to_ppb(scaled);
        assert!((ppb_to_scaled_ppm(ppb as f64) - scaled).abs() <= 33, "{scaled}");
    }
}

#[test]
fn a_multicast_filter_sets_the_table_bits_of_its_addresses_and_none_lets_all_in() {
    // Bits 47 to 36: the last byte and the top of the one before.
    assert_eq!(mta_bit([0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb]), 0xfb0);
    assert_eq!(mta_bit([0x33, 0x33, 0x00, 0x00, 0x00, 0x01]), 0x010);
    for part in PARTS {
        let (nic, mut driver) = started(part);
        assert_ne!(nic.borrow().reg(RCTL) & RCTL_MPE, 0, "all of them, until told");
        driver.set_multicast(Some(&[
            [0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb],
            [0x33, 0x33, 0x00, 0x00, 0x00, 0x01],
        ]));
        let nic_ = nic.borrow();
        assert_eq!(nic_.reg(RCTL) & RCTL_MPE, 0);
        assert_ne!(nic_.reg(RCTL) & RCTL_EN, 0, "still receiving");
        for bit in [0xfb0, 0x010] {
            assert_eq!(nic_.reg(MTA + 4 * (bit >> 5)), 1 << (bit & 31), "{bit:#x}");
        }
        let set: u32 = (0..128).map(|i| nic_.reg(MTA + 4 * i).count_ones()).sum();
        assert_eq!(set, 2);
        drop(nic_);
        driver.set_multicast(None);
        assert_ne!(nic.borrow().reg(RCTL) & RCTL_MPE, 0);
    }
}
