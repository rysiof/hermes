use super::frame::*;
use super::mac::*;
use std::vec::Vec;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

// Frames that scapy 2.8.0's Dot15d4FCS built, its FCS and all, for this to be held to something it didn't write.
const SCAPY_SHORT: &str = "618842cdab0100020068656c6c6fd45c";
const SCAPY_EXTENDED: &str = "61cc07cefa7766554433221100010000000036cef441602fb6";
const SCAPY_ACK: &str = "020042aed4";
const SCAPY_BROADCAST: &str = "41c8c8cdabffff010000000036cef4781d10";

#[test]
fn fcs_is_crc16_kermit() {
    // The catalogue's check value for CRC-16/KERMIT.
    assert_eq!(fcs(b"123456789"), 0x2189);
    assert_eq!(fcs(b""), 0);
}

#[test]
fn writes_what_scapy_does() {
    let mut out = [0; MAX_PSDU];
    let header = Header::data(0x42, 0xabcd, Address::Short(1), Address::Short(2));
    let length = write(&mut out, &header, b"hello").unwrap();
    assert_eq!(out[..length], hex(SCAPY_SHORT)[..]);

    let header = Header::data(
        7,
        0xface,
        Address::Extended(0x0011_2233_4455_6677),
        Address::Extended(0xf4ce_3600_0000_0001),
    );
    let length = write(&mut out, &header, &[0x41, 0x60]).unwrap();
    assert_eq!(out[..length], hex(SCAPY_EXTENDED)[..]);

    assert_eq!(ack(0x42, false)[..], hex(SCAPY_ACK)[..]);

    let header = Header::data(
        200,
        0xabcd,
        Address::Short(BROADCAST),
        Address::Extended(0xf4ce_3600_0000_0001),
    );
    assert!(!header.ack_request);
    let length = write(&mut out, &header, b"x").unwrap();
    assert_eq!(out[..length], hex(SCAPY_BROADCAST)[..]);
}

#[test]
fn reads_what_scapy_wrote() {
    let psdu = hex(SCAPY_EXTENDED);
    let frame = Frame::parse(&psdu).unwrap();
    assert_eq!(frame.header.frame_type, FrameType::Data);
    assert!(frame.header.ack_request);
    assert_eq!(frame.header.seq, 7);
    assert_eq!(frame.header.dst_pan, Some(0xface));
    assert_eq!(frame.header.src_pan, Some(0xface));
    assert_eq!(frame.header.dst, Address::Extended(0x0011_2233_4455_6677));
    assert_eq!(frame.header.src, Address::Extended(0xf4ce_3600_0000_0001));
    assert_eq!(frame.payload, &[0x41, 0x60]);
    assert_eq!(acked_seq(&hex(SCAPY_ACK)), Some(0x42));
}

#[test]
fn every_bit_of_a_frame_is_covered_by_its_fcs() {
    let good = hex(SCAPY_SHORT);
    for bit in 0..good.len() * 8 {
        let mut bad = good.clone();
        bad[bit / 8] ^= 1 << (bit % 8);
        assert_eq!(Frame::parse(&bad), Err(FrameError::Fcs), "bit {bit}");
    }
    let mut ack_bad = hex(SCAPY_ACK);
    ack_bad[2] ^= 1;
    assert_eq!(acked_seq(&ack_bad), None);
}

#[test]
fn short_and_reserved_frames_are_refused() {
    assert_eq!(Frame::parse(&[1, 2, 3]), Err(FrameError::Length));
    // Addressing mode 1 is reserved.
    let mut psdu = [0x01, 0x04, 0x00, 0, 0];
    seal(&mut psdu);
    assert_eq!(Frame::parse(&psdu), Err(FrameError::Reserved));
    // A destination PAN and address that aren't all there.
    let mut psdu = [0x41, 0x08, 0x00, 0xcd, 0, 0];
    seal(&mut psdu);
    assert_eq!(Frame::parse(&psdu), Err(FrameError::Length));
    // PAN ID compression with no destination to take the source's PAN from.
    let mut psdu = [0x41, 0x80, 0x00, 0x01, 0x00, 0, 0];
    seal(&mut psdu);
    assert_eq!(Frame::parse(&psdu), Err(FrameError::Reserved));
    let header = Header::data(0, 1, Address::Short(1), Address::Short(2));
    assert_eq!(write(&mut [0; MAX_PSDU], &header, &[0; 120]), Err(FrameError::Length));
}

const ME: Identity = Identity {
    pan: 0xabcd,
    short: 0x0001,
    extended: 0x0011_2233_4455_6677,
    coordinator: false,
};

fn frame(dst_pan: u16, dst: Address, src: Address, seq: u8, ack_request: bool) -> Vec<u8> {
    let mut header = Header::data(seq, dst_pan, dst, src);
    header.ack_request = ack_request;
    let mut out = [0; MAX_PSDU];
    let length = write(&mut out, &header, b"payload").unwrap();
    out[..length].to_vec()
}

#[test]
fn takes_frames_for_its_pan_and_address_and_acknowledges_unicast() {
    let mut dups = Duplicates::<4>::new();
    let other = Address::Short(2);
    let v = receive(&ME, &mut dups, &frame(0xabcd, Address::Short(1), other, 1, true));
    assert_eq!(
        v,
        Verdict {
            ack: true,
            take: Ok(())
        }
    );
    let v = receive(
        &ME,
        &mut dups,
        &frame(0xabcd, Address::Extended(ME.extended), other, 2, true),
    );
    assert_eq!(
        v,
        Verdict {
            ack: true,
            take: Ok(())
        }
    );
    // Broadcast is taken but never acknowledged, even if it asks.
    let v = receive(
        &ME,
        &mut dups,
        &frame(0xabcd, Address::Short(BROADCAST), other, 3, true),
    );
    assert_eq!(
        v,
        Verdict {
            ack: false,
            take: Ok(())
        }
    );
    let v = receive(&ME, &mut dups, &frame(BROADCAST, Address::Short(1), other, 4, true));
    assert_eq!(
        v,
        Verdict {
            ack: false,
            take: Ok(())
        }
    );
    // Another PAN, or another device.
    let v = receive(&ME, &mut dups, &frame(0x1234, Address::Short(1), other, 5, true));
    assert_eq!(v.take, Err(Dropped::NotForUs));
    assert!(!v.ack);
    let v = receive(&ME, &mut dups, &frame(0xabcd, Address::Short(3), other, 6, true));
    assert_eq!(v.take, Err(Dropped::NotForUs));
    assert!(!v.ack);
    let v = receive(&ME, &mut dups, &frame(0xabcd, Address::Extended(1), other, 7, true));
    assert_eq!(v.take, Err(Dropped::NotForUs));
    // No short address is no short address, whatever a frame's sent to.
    let none = Identity { short: NO_SHORT, ..ME };
    let v = receive(
        &none,
        &mut dups,
        &frame(0xabcd, Address::Short(NO_SHORT), other, 8, true),
    );
    assert_eq!(v.take, Err(Dropped::NotForUs));
    // An acknowledgement is never a frame to take, and a bad FCS is nothing at all.
    let v = receive(&ME, &mut dups, &ack(9, false));
    assert_eq!(
        v,
        Verdict {
            ack: false,
            take: Err(Dropped::Ack)
        }
    );
    let mut bad = frame(0xabcd, Address::Short(1), other, 10, true);
    bad[4] ^= 0x10;
    assert_eq!(
        receive(&ME, &mut dups, &bad),
        Verdict {
            ack: false,
            take: Err(Dropped::Bad)
        }
    );
}

#[test]
fn only_a_coordinator_takes_frames_with_no_destination() {
    let mut header = Header::data(1, 0xabcd, Address::None, Address::Short(2));
    header.ack_request = false;
    let mut out = [0; MAX_PSDU];
    let length = write(&mut out, &header, b"x").unwrap();
    let mut dups = Duplicates::<4>::new();
    assert_eq!(receive(&ME, &mut dups, &out[..length]).take, Err(Dropped::NotForUs));
    let coordinator = Identity {
        coordinator: true,
        ..ME
    };
    assert_eq!(receive(&coordinator, &mut dups, &out[..length]).take, Ok(()));
    header.src_pan = Some(0x9999);
    let length = write(&mut out, &header, b"x").unwrap();
    assert_eq!(
        receive(&coordinator, &mut dups, &out[..length]).take,
        Err(Dropped::NotForUs)
    );
}

#[test]
fn a_retransmission_is_acknowledged_but_not_taken_again() {
    let mut dups = Duplicates::<2>::new();
    let a = Address::Short(2);
    let b = Address::Extended(5);
    let first = frame(0xabcd, Address::Short(1), a, 9, true);
    assert_eq!(
        receive(&ME, &mut dups, &first),
        Verdict {
            ack: true,
            take: Ok(())
        }
    );
    assert_eq!(
        receive(&ME, &mut dups, &first),
        Verdict {
            ack: true,
            take: Err(Dropped::Duplicate)
        }
    );
    // Another source's frame with the same number isn't a duplicate, and neither is the next from the first.
    assert_eq!(
        receive(&ME, &mut dups, &frame(0xabcd, Address::Short(1), b, 9, true)).take,
        Ok(())
    );
    assert_eq!(
        receive(&ME, &mut dups, &frame(0xabcd, Address::Short(1), a, 10, true)).take,
        Ok(())
    );
    assert_eq!(
        receive(&ME, &mut dups, &frame(0xabcd, Address::Short(1), a, 10, true)).take,
        Err(Dropped::Duplicate)
    );
}

/// A channel that's busy for its first `busy` assessments, and loses the first `lost` acknowledgements.
struct Script {
    busy: u32,
    lost: u32,
    random: u32,
    delays: Vec<u32>,
    sent: Vec<(Vec<u8>, Option<u8>)>,
    ccas: u32,
}

impl Script {
    fn new(busy: u32, lost: u32) -> Self {
        Script {
            busy,
            lost,
            random: 0x1234_5678,
            delays: Vec::new(),
            sent: Vec::new(),
            ccas: 0,
        }
    }
}

impl Phy for Script {
    fn random(&mut self) -> u32 {
        self.random = self.random.wrapping_mul(1_103_515_245).wrapping_add(12345);
        self.random >> 8
    }

    fn delay_us(&mut self, us: u32) {
        self.delays.push(us);
    }

    fn channel_clear(&mut self) -> bool {
        self.ccas += 1;
        if self.busy > 0 {
            self.busy -= 1;
            false
        } else {
            true
        }
    }

    fn send(&mut self, psdu: &[u8], ack: Option<u8>) -> bool {
        self.sent.push((psdu.to_vec(), ack));
        if self.lost > 0 {
            self.lost -= 1;
            false
        } else {
            true
        }
    }
}

#[test]
fn csma_backs_off_within_its_exponent_and_gives_up_after_its_backoffs() {
    let mut csma = Csma::new(Params::DEFAULT);
    for r in 0..64 {
        assert!(csma.backoff_us(r) <= 7 * UNIT_BACKOFF_US);
        assert_eq!(csma.backoff_us(r) % UNIT_BACKOFF_US, 0);
    }
    assert_eq!(csma.backoff_us(7), 7 * UNIT_BACKOFF_US);
    // BE goes 3, 4, 5 and stays at macMaxBE.
    assert!(csma.busy());
    assert_eq!(csma.backoff_us(u32::MAX), 15 * UNIT_BACKOFF_US);
    assert!(csma.busy());
    assert!(csma.busy());
    assert_eq!(csma.backoff_us(u32::MAX), 31 * UNIT_BACKOFF_US);
    assert!(csma.busy());
    assert_eq!(csma.backoffs(), 4);
    assert!(!csma.busy());

    // Busy for as many CCAs as are allowed, it's a channel access failure, and nothing's sent.
    let mut phy = Script::new(5, 0);
    let outcome = transmit(&mut phy, Params::DEFAULT, b"frame", Some(1));
    assert_eq!(outcome, Outcome::ChannelAccessFailure { transmissions: 0 });
    assert_eq!(phy.ccas, 5);
    assert!(phy.sent.is_empty());
    // One fewer, and it gets through on the last.
    let mut phy = Script::new(4, 0);
    assert_eq!(
        transmit(&mut phy, Params::DEFAULT, b"frame", Some(1)),
        Outcome::Sent { transmissions: 1 }
    );
    assert_eq!(phy.ccas, 5);
    assert_eq!(phy.delays.len(), 5);
}

#[test]
fn retransmits_until_acknowledged_and_no_more_than_allowed() {
    let mut phy = Script::new(0, 2);
    assert_eq!(
        transmit(&mut phy, Params::DEFAULT, b"frame", Some(7)),
        Outcome::Sent { transmissions: 3 }
    );
    assert_eq!(phy.sent.len(), 3);
    assert!(phy.sent.iter().all(|(psdu, ack)| psdu == b"frame" && *ack == Some(7)));
    // Each transmission has CSMA-CA of its own.
    assert_eq!(phy.ccas, 3);

    let mut phy = Script::new(0, 100);
    assert_eq!(
        transmit(&mut phy, Params::DEFAULT, b"frame", Some(7)),
        Outcome::NoAck { transmissions: 4 }
    );
    assert_eq!(phy.sent.len(), 4);

    // A frame that doesn't ask for one is sent once, acknowledged or not.
    let mut phy = Script::new(0, 100);
    assert_eq!(
        transmit(&mut phy, Params::DEFAULT, b"frame", None),
        Outcome::Sent { transmissions: 1 }
    );
    assert_eq!(phy.sent.len(), 1);
}
