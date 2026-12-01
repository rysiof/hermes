use super::*;
use crate::ethernet::models::lan9118::{Chip, ChipRegs, DATA_WORDS, STATUSES};
use std::cell::RefCell;
use std::rc::Rc;
use std::vec::Vec;

const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const CONFIGURED: [u8; 6] = [0x02, 0x00, 0x00, 0x91, 0x18, 0x01];

fn started() -> (Rc<RefCell<Chip>>, Lan9118<ChipRegs>) {
    let chip = Chip::new(Some(MAC));
    let driver = Lan9118::start(ChipRegs(chip.clone()), CONFIGURED).unwrap();
    (chip, driver)
}

fn frame(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
        .collect()
}

#[test]
fn starting_resets_it_and_takes_the_address_its_eeprom_loaded_or_else_the_configured_one() {
    let (chip, driver) = started();
    assert_eq!(driver.mac(), MAC);
    let chip_ = chip.borrow();
    assert_eq!(chip_.resets, 1);
    let control = chip_.mac_regs[usize::from(MAC_CR)];
    assert_eq!(control & (MAC_CR_RXEN | MAC_CR_TXEN), MAC_CR_RXEN | MAC_CR_TXEN);
    // Not promiscuous, as reset left it, but all multicast.
    assert_eq!(control & MAC_CR_PROMISCUOUS, 0);
    assert_ne!(control & MAC_CR_MULTICAST_PASS, 0);
    assert_ne!(chip_.reg(TX_CFG) & TX_CFG_ON, 0);
    assert_ne!(chip_.reg(TX_CFG) & TX_CFG_STATUS_OVERRUN, 0);
    assert_eq!(chip_.reg(IRQ_CFG), IRQ_CFG_ENABLE | IRQ_CFG_ACTIVE_HIGH);
    drop(chip_);
    let chip = Chip::new(None);
    let driver = Lan9118::start(ChipRegs(chip.clone()), CONFIGURED).unwrap();
    assert_eq!(driver.mac(), CONFIGURED);
    assert_eq!(chip.borrow().mac_regs[usize::from(MAC_ADDRH)], 0x0118);
}

#[test]
fn a_chip_that_is_not_there_or_has_no_address_does_not_start() {
    let chip = Chip::new(Some(MAC));
    chip.borrow_mut().absent = true;
    assert_eq!(
        Lan9118::start(ChipRegs(chip), MAC).err(),
        Some(StartError::NotResponding)
    );
    let chip = Chip::new(None);
    assert_eq!(
        Lan9118::start(ChipRegs(chip), [0; 6]).err(),
        Some(StartError::NotResponding)
    );
}

#[test]
fn frames_go_out_whole_with_both_command_words_and_every_length_survives() {
    let (chip, mut driver) = started();
    let mut expected = Vec::new();
    for length in (MIN_FRAME..=MAX_FRAME)
        .step_by(37)
        .chain([MIN_FRAME + 1, MIN_FRAME + 2, MIN_FRAME + 3, MAX_FRAME])
    {
        let frame = frame(length, length as u8);
        driver.send(&frame).unwrap();
        expected.push(frame);
    }
    assert_eq!(chip.borrow().sent, expected);
    assert_eq!(driver.send(&frame(MIN_FRAME - 1, 0)), Err(FrameError::BadLength));
    assert_eq!(driver.send(&frame(MAX_FRAME + 1, 0)), Err(FrameError::BadLength));
}

#[test]
fn a_full_transmit_fifo_is_waited_for_rather_than_overrun() {
    let (chip, mut driver) = started();
    chip.borrow_mut().tx_room = 100;
    assert_eq!(driver.send(&frame(100, 1)), Err(FrameError::Full));
    driver.send(&frame(80, 2)).unwrap();
    assert_eq!(chip.borrow().sent.len(), 1);
}

#[test]
fn frames_come_in_whole_without_their_check_sequence_for_every_length() {
    let (chip, mut driver) = started();
    let mut buffer = [0; MAX_FRAME];
    for length in (MIN_FRAME..=MAX_FRAME).step_by(41).chain([15, 16, 17, MAX_FRAME]) {
        let frame = frame(length, length as u8);
        assert!(chip.borrow_mut().deliver(&frame));
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got], &frame[..], "{length}");
    }
    assert_eq!(driver.receive(&mut buffer), Ok(None));
}

#[test]
fn bad_frames_are_skipped_short_ones_word_by_word_and_long_ones_by_fast_forward() {
    let (chip, mut driver) = started();
    chip.borrow_mut().deliver_with(&frame(1000, 1), true);
    chip.borrow_mut().deliver_with(&frame(8, 2), true);
    chip.borrow_mut().deliver(&frame(70, 3));
    let mut buffer = [0; MAX_FRAME];
    let got = driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(&buffer[..got], &frame(70, 3)[..]);
    assert_eq!(chip.borrow().fast_forwards, 1);
    assert_eq!(driver.counts().dropped, 2);
    // Nothing's left over to be read as the start of something else.
    assert_eq!(driver.receive(&mut buffer), Ok(None));
    chip.borrow_mut().deliver(&frame(64, 4));
    let got = driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(&buffer[..got], &frame(64, 4)[..]);
}

#[test]
fn a_buffer_too_small_loses_the_frame_and_what_follows_is_whole() {
    let (chip, mut driver) = started();
    chip.borrow_mut().deliver(&frame(300, 1));
    chip.borrow_mut().deliver(&frame(60, 2));
    let mut small = [0; 100];
    assert_eq!(driver.receive(&mut small), Err(FrameError::TooSmall));
    let got = driver.receive(&mut small).unwrap().unwrap();
    assert_eq!(&small[..got], &frame(60, 2)[..]);
}

#[test]
fn full_fifos_turn_frames_away_and_take_them_again_once_read() {
    let (chip, mut driver) = started();
    let mut taken = 0;
    while chip.borrow_mut().deliver(&frame(60, taken as u8)) {
        taken += 1;
    }
    assert!((DATA_WORDS / 17..=STATUSES).contains(&taken), "{taken}");
    let mut buffer = [0; MAX_FRAME];
    for index in 0..taken {
        let got = driver.receive(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..got], &frame(60, index as u8)[..]);
    }
    assert!(chip.borrow_mut().deliver(&frame(60, 200)));
}

#[test]
fn its_interrupt_is_for_a_frames_status_and_taking_it_clears_it() {
    let (chip, mut driver) = started();
    assert!(!chip.borrow().interrupting());
    chip.borrow_mut().deliver(&frame(60, 1));
    assert!(chip.borrow().interrupting());
    assert_eq!(take_interrupt(driver.regs()), INT_RSFL);
    // Still there, so the status level's still reached until the frame's taken.
    let mut buffer = [0; MAX_FRAME];
    driver.receive(&mut buffer).unwrap().unwrap();
    assert_eq!(take_interrupt(driver.regs()), 0);
    assert!(!chip.borrow().interrupting());
}

#[test]
fn the_link_is_what_its_phy_says() {
    let (chip, mut driver) = started();
    assert!(driver.link_up());
    chip.borrow_mut().link = false;
    assert!(!driver.link_up());
}

#[test]
fn a_multicast_filter_sets_the_hash_bits_of_its_addresses_and_none_lets_all_in() {
    // Worked out the other way, as Linux's ether_crc is: bitrev32 of crc32_le(~0), from Python's zlib.
    assert_eq!(hash_index([0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb]), 15);
    assert_eq!(hash_index([0x33, 0x33, 0x00, 0x00, 0x00, 0x01]), 62);
    assert_eq!(hash_index([0x01, 0x00, 0x5e, 0x00, 0x00, 0x01]), 31);
    assert_eq!(hash_index([0x33, 0x33, 0xff, 0x12, 0x34, 0x56]), 2);
    let (chip, mut driver) = started();
    driver
        .set_multicast(Some(&[
            [0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb],
            [0x33, 0x33, 0x00, 0x00, 0x00, 0x01],
        ]))
        .unwrap();
    let chip_ = chip.borrow();
    let control = chip_.mac_regs[usize::from(MAC_CR)];
    assert_eq!(control & MAC_CR_MULTICAST_PASS, 0);
    assert_ne!(control & MAC_CR_HASH_MULTICAST, 0);
    assert_ne!(control & MAC_CR_RXEN, 0);
    assert_eq!(chip_.mac_regs[usize::from(MAC_HASHL)], 1 << 15);
    assert_eq!(chip_.mac_regs[usize::from(MAC_HASHH)], 1 << (62 - 32));
    drop(chip_);
    driver.set_multicast(None).unwrap();
    let control = chip.borrow().mac_regs[usize::from(MAC_CR)];
    assert_ne!(control & MAC_CR_MULTICAST_PASS, 0);
    assert_eq!(control & MAC_CR_HASH_MULTICAST, 0);
}
