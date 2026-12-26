//! A network server's side written here, for what a real one wouldn't send: forged MICs, replays, rollovers and ADR's
//! corners. `tests/lorawan_ns.rs` has a network server in Python, written from the specification, at the other end.

extern crate std;

use super::*;
use std::vec::Vec;

const APP_KEY: [u8; 16] = [
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];

fn identity() -> Identity {
    Identity {
        dev_eui: [0x00, 0x04, 0xa3, 0x0b, 0x00, 0x1a, 0x2b, 0x3c],
        join_eui: [0x70, 0xb3, 0xd5, 0x7e, 0xd0, 0x00, 0x00, 0x01],
        app_key: APP_KEY,
    }
}

/// AES's decryption is what the network server encrypts a JoinAccept with: done here by the inverse cipher.
fn aes_decrypt(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    use aes::Aes128;
    use aes::cipher::{BlockCipherDecrypt, KeyInit};
    let mut b = (*block).into();
    Aes128::new(&(*key).into()).decrypt_block(&mut b);
    b.into()
}

struct Network {
    dev_addr: u32,
    nwk: [u8; 16],
    app: [u8; 16],
    fcnt_down: u32,
}

impl Network {
    fn accept(device: &mut Device) -> Self {
        let mut request = [0; 23];
        device.join_request(&mut request).unwrap();
        assert_eq!(mic(&APP_KEY, &request[..19]), request[19..]);
        let dev_nonce = &request[17..19];
        let mut accept = Vec::from([0x20, 1, 2, 3, 0x13, 0, 0, 0x78, 0x56, 0x34, 0x12, 0x03, 1]);
        let m = mic(&APP_KEY, &accept);
        accept.extend_from_slice(&m);
        let mut frame = accept.clone();
        for block in frame[1..].chunks_mut(16) {
            let encrypted = aes_decrypt(&APP_KEY, &(&*block).try_into().unwrap());
            block.copy_from_slice(&encrypted);
        }
        device.join_accept(&mut frame).unwrap();
        let derive = |kind: u8| {
            let mut block = [0u8; 16];
            block[0] = kind;
            block[1..4].copy_from_slice(&accept[1..4]);
            block[4..7].copy_from_slice(&accept[4..7]);
            block[7..9].copy_from_slice(dev_nonce);
            encrypt_block(&APP_KEY, &block)
        };
        Self {
            dev_addr: 0x1234_5678,
            nwk: derive(1),
            app: derive(2),
            fcnt_down: 0,
        }
    }

    fn downlink(&mut self, confirmed: bool, fopts: &[u8], port: Option<u8>, payload: &[u8]) -> Vec<u8> {
        let mtype = if confirmed {
            MTYPE_CONFIRMED_DOWN
        } else {
            MTYPE_UNCONFIRMED_DOWN
        };
        let mut frame = Vec::from([mtype << 5]);
        frame.extend_from_slice(&self.dev_addr.to_le_bytes());
        frame.push(fopts.len() as u8);
        frame.extend_from_slice(&(self.fcnt_down as u16).to_le_bytes());
        frame.extend_from_slice(fopts);
        if let Some(port) = port {
            frame.push(port);
            let mut data = payload.to_vec();
            let key = if port == 0 { &self.nwk } else { &self.app };
            crypt_payload(key, false, self.dev_addr, self.fcnt_down, &mut data);
            frame.extend(data);
        }
        let m = frame_mic(&self.nwk, false, self.dev_addr, self.fcnt_down, &frame).unwrap();
        frame.extend_from_slice(&m);
        self.fcnt_down += 1;
        frame
    }

    /// An uplink's FCtrl, FOpts and decrypted payload, its MIC checked.
    fn uplink(&self, frame: &[u8], fcnt: u32) -> (u8, Vec<u8>, Vec<u8>) {
        let length = frame.len();
        assert_eq!(
            frame_mic(&self.nwk, true, self.dev_addr, fcnt, &frame[..length - 4]).unwrap(),
            frame[length - 4..]
        );
        let fopts = usize::from(frame[5] & 0x0f);
        let mut payload = frame[9 + fopts..length - 4].to_vec();
        crypt_payload(&self.app, true, self.dev_addr, fcnt, &mut payload);
        (frame[5], frame[8..8 + fopts].to_vec(), payload)
    }
}

#[test]
fn join_then_data_both_ways() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    assert_eq!(device.dev_addr(), Some(0x1234_5678));
    assert_eq!(device.rx_settings(), Some((3, 0)));
    let mut out = [0; MAX_FRAME];
    let (length, windows) = device.uplink(2, b"temperature 21.5", false, &mut out).unwrap();
    assert_eq!(windows, Windows { rx1: 1000, rx2: 2000 });
    let (fctrl, _, payload) = network.uplink(&out[..length], 0);
    assert_eq!(payload, b"temperature 21.5");
    assert_eq!(fctrl & FCTRL_ADR, FCTRL_ADR);
    let mut down = network.downlink(true, &[], Some(5), b"set point 20");
    let got = device.downlink(&mut down).unwrap();
    assert_eq!(
        (got.port, got.payload, got.confirmed),
        (Some(5), &b"set point 20"[..], true)
    );
    // The confirmed downlink is acknowledged in the next uplink.
    let (length, _) = device.uplink(2, b"ok", false, &mut out).unwrap();
    assert_eq!(network.uplink(&out[..length], 1).0 & FCTRL_ACK, FCTRL_ACK);
    let (length, _) = device.uplink(2, b"ok", false, &mut out).unwrap();
    assert_eq!(network.uplink(&out[..length], 2).0 & FCTRL_ACK, 0);
}

#[test]
fn a_forged_or_replayed_downlink_is_dropped() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    let mut down = network.downlink(false, &[], Some(1), b"first");
    let replay = down.clone();
    device.downlink(&mut down).unwrap();
    let mut again = replay.clone();
    assert_eq!(device.downlink(&mut again), Err(LoraError::Replay));
    let mut forged = network.downlink(false, &[], Some(1), b"second");
    forged[10] ^= 1;
    assert_eq!(device.downlink(&mut forged), Err(LoraError::BadMic));
    // The forged one didn't move the counter: the next real one, one past it, is taken.
    let mut next = network.downlink(false, &[], Some(1), b"third");
    assert_eq!(device.downlink(&mut next).unwrap().fcnt, 2);
}

#[test]
fn the_downlink_counter_rolls_over_16_bits() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    network.fcnt_down = 0xfffe;
    let mut down = network.downlink(false, &[], None, &[]);
    device.downlink(&mut down).unwrap();
    // 0x1_0001 is sent as 0x0001, after 0xffff was skipped.
    network.fcnt_down = 0x1_0001;
    let mut down = network.downlink(false, &[], Some(1), b"x");
    assert_eq!(device.downlink(&mut down).unwrap().fcnt, 0x1_0001);
}

#[test]
fn a_join_accept_with_a_wrong_mic_or_unasked_is_refused() {
    let mut device = Device::new(identity(), None);
    let mut frame = [0x20; 17];
    assert_eq!(device.join_accept(&mut frame), Err(LoraError::NotJoined));
    let mut request = [0; 23];
    device.join_request(&mut request).unwrap();
    assert_eq!(device.join_accept(&mut frame), Err(LoraError::BadMic));
    assert!(!device.is_joined());
    // Each JoinRequest has a new DevNonce, from the last one kept.
    let first = u16::from_le_bytes(request[17..19].try_into().unwrap());
    device.join_request(&mut request).unwrap();
    assert_eq!(u16::from_le_bytes(request[17..19].try_into().unwrap()), first + 1);
    let mut later = Device::new(identity(), Some(device.last_dev_nonce()));
    later.join_request(&mut request).unwrap();
    assert_eq!(u16::from_le_bytes(request[17..19].try_into().unwrap()), first + 2);
}

#[test]
fn link_adr_req_is_taken_and_answered() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    // DR5, TX power 2, channels 0 to 2 and 4, NbTrans 1.
    let mut down = network.downlink(false, &[CID_LINK_ADR, 0x52, 0x05, 0x00, 0x01], None, &[]);
    device.downlink(&mut down).unwrap();
    assert_eq!(
        (device.data_rate(), device.tx_power(), device.channel_mask()),
        (5, 2, 0x05)
    );
    let mut out = [0; MAX_FRAME];
    let (length, _) = device.uplink(1, b"x", false, &mut out).unwrap();
    let (_, fopts, _) = network.uplink(&out[..length], 0);
    assert_eq!(fopts, [CID_LINK_ADR, 0x07]);
    // An impossible data rate: nothing of it's done, and the answer says which part.
    let mut down = network.downlink(false, &[CID_LINK_ADR, 0x91, 0x01, 0x00, 0x01], None, &[]);
    device.downlink(&mut down).unwrap();
    assert_eq!(
        (device.data_rate(), device.tx_power(), device.channel_mask()),
        (5, 2, 0x05)
    );
    let (length, _) = device.uplink(1, b"x", false, &mut out).unwrap();
    assert_eq!(network.uplink(&out[..length], 1).1, [CID_LINK_ADR, 0x05]);
}

#[test]
fn adr_ack_req_after_the_limit_and_backing_off() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    let mut down = network.downlink(false, &[CID_LINK_ADR, 0x50, 0x07, 0x00, 0x01], None, &[]);
    device.downlink(&mut down).unwrap();
    let mut out = [0; MAX_FRAME];
    let mut fcnt = 0;
    let mut send = |device: &mut Device, network: &Network| {
        let (length, _) = device.uplink(1, b"x", false, &mut out).unwrap();
        let fctrl = network.uplink(&out[..length], fcnt).0;
        fcnt += 1;
        fctrl
    };
    for _ in 0..ADR_ACK_LIMIT {
        assert_eq!(send(&mut device, network) & FCTRL_ADR_ACK_REQ, 0);
    }
    assert_eq!(send(&mut device, network) & FCTRL_ADR_ACK_REQ, FCTRL_ADR_ACK_REQ);
    assert_eq!(device.data_rate(), 5);
    for _ in 1..ADR_ACK_DELAY {
        send(&mut device, network);
    }
    assert_eq!(device.data_rate(), 4);
    for _ in 0..ADR_ACK_DELAY {
        send(&mut device, network);
    }
    assert_eq!(device.data_rate(), 3);
    // A downlink says the network's there: no more asking.
    let mut down = network.downlink(false, &[], None, &[]);
    device.downlink(&mut down).unwrap();
    assert_eq!(send(&mut device, network) & FCTRL_ADR_ACK_REQ, 0);
}

/// MAC commands in FOpts and on port 0 both: discarded, and the counter not moved (LoRaWAN 1.0.3 §4.3.1.6).
#[test]
fn fopts_with_port_0_are_discarded() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    let mut down = network.downlink(
        false,
        &[CID_LINK_ADR, 0x50, 0x07, 0x00, 0x01],
        Some(0),
        &[CID_LINK_ADR, 0x50, 0x07, 0x00, 0x01],
    );
    assert_eq!(device.downlink(&mut down), Err(LoraError::Malformed));
    assert_eq!(device.data_rate(), 0);
    let mut next = network.downlink(false, &[], Some(0), &[CID_LINK_ADR, 0x50, 0x07, 0x00, 0x01]);
    // Commands alone are done, and not handed on as if they were the application's.
    let next = device.downlink(&mut next).unwrap();
    assert_eq!((next.fcnt, next.port, next.payload), (1, None, &[][..]));
    assert_eq!(device.data_rate(), 5);
}

/// LinkADRReq's ChMaskCntl: 6 turns every channel there is on whatever the mask; 0 refuses channels that aren't there;
/// others are refused, and nothing of a refused request is done.
#[test]
fn link_adr_req_channel_mask_control() {
    let mut device = Device::new(identity(), None);
    let network = &mut Network::accept(&mut device);
    let mut out = [0; MAX_FRAME];
    let mut fcnt = 0;
    let mut ask = |device: &mut Device, network: &mut Network, mask: u16, redundancy: u8| {
        let mask = mask.to_le_bytes();
        let mut down = network.downlink(false, &[CID_LINK_ADR, 0x31, mask[0], mask[1], redundancy], None, &[]);
        device.downlink(&mut down).unwrap();
        let (length, _) = device.uplink(1, b"x", false, &mut out).unwrap();
        let answer = network.uplink(&out[..length], fcnt).1;
        fcnt += 1;
        answer
    };
    assert_eq!(ask(&mut device, network, 0x0001, 0x01), [CID_LINK_ADR, 0x07]);
    assert_eq!(device.channel_mask(), 0x0001);
    // ChMaskCntl 6: all on, the mask ignored.
    assert_eq!(ask(&mut device, network, 0x0000, 0x61), [CID_LINK_ADR, 0x07]);
    assert_eq!(device.channel_mask(), DEFINED_CHANNELS);
    // A channel that isn't there, or ChMaskCntl 1: refused, and nothing changed.
    assert_eq!(ask(&mut device, network, 0x0009, 0x01), [CID_LINK_ADR, 0x06]);
    assert_eq!(ask(&mut device, network, 0x0001, 0x11), [CID_LINK_ADR, 0x06]);
    assert_eq!(device.channel_mask(), DEFINED_CHANNELS);
}

/// A frame bigger than any LoRaWAN frame is refused, not a panic.
#[test]
fn an_oversized_downlink_is_refused() {
    let mut device = Device::new(identity(), None);
    let _network = Network::accept(&mut device);
    let mut huge = std::vec![0x60u8; 600];
    huge[1..5].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    assert_eq!(device.downlink(&mut huge), Err(LoraError::TooLong));
}
