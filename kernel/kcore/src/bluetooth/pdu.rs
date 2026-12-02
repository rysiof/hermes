//! What goes on air: the advertising channel's PDUs, the data channel's header, and LL control PDUs. Vol 6 Part B
//! 2.3 and 2.4. A PDU here is its two bytes of header then its payload, as the nRF's RADIO has them in RAM with
//! S0 of a byte, LENGTH of 8 bits and no S1; the preamble, access address and CRC are the radio's.

use super::Address;

/// The access address of every advertising channel PDU, Vol 6 Part B 2.1.2.
pub const ADV_ACCESS_ADDRESS: u32 = 0x8e89_bed6;
/// The CRC's initial value on the advertising channels.
pub const ADV_CRC_INIT: u32 = 0x55_5555;
/// The longest advertising data, or scan response data, in a legacy PDU.
pub const MAX_ADV_DATA: usize = 31;
/// The longest data channel payload with no Data Length Extension, which is the longest anything here sends.
pub const MAX_DATA_PAYLOAD: usize = 27;
/// The longest PDU a receiver here takes: the header, and an advertising PDU's 37 bytes or a data PDU's 27 with
/// a MIC.
pub const MAX_PDU: usize = 2 + 37;

/// An advertising channel PDU's type, the header's low four bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AdvType {
    AdvInd = 0,
    AdvDirectInd = 1,
    AdvNonconnInd = 2,
    ScanReq = 3,
    ScanRsp = 4,
    ConnectInd = 5,
    AdvScanInd = 6,
}

impl AdvType {
    fn from_bits(bits: u8) -> Option<Self> {
        Some(match bits {
            0 => Self::AdvInd,
            1 => Self::AdvDirectInd,
            2 => Self::AdvNonconnInd,
            3 => Self::ScanReq,
            4 => Self::ScanRsp,
            5 => Self::ConnectInd,
            6 => Self::AdvScanInd,
            _ => return None,
        })
    }
}

/// An advertising channel PDU, taken apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AdvPdu<'a> {
    /// ADV_IND, ADV_NONCONN_IND and ADV_SCAN_IND: who's advertising, and its data.
    Adv {
        kind: AdvType,
        adv: Address,
        data: &'a [u8],
        chsel: bool,
    },
    /// ADV_DIRECT_IND, to one initiator.
    Direct {
        adv: Address,
        target: Address,
        chsel: bool,
    },
    ScanReq {
        scanner: Address,
        adv: Address,
    },
    ScanRsp {
        adv: Address,
        data: &'a [u8],
    },
    ConnectInd {
        initiator: Address,
        adv: Address,
        ll: ConnectParams,
        chsel: bool,
    },
}

/// CONNECT_IND's LLData: what the two ends of the connection are to agree on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnectParams {
    pub access_address: u32,
    pub crc_init: u32,
    /// In 1.25 ms.
    pub win_size: u8,
    /// In 1.25 ms.
    pub win_offset: u16,
    /// In 1.25 ms.
    pub interval: u16,
    pub latency: u16,
    /// In 10 ms.
    pub timeout: u16,
    pub channel_map: [u8; 5],
    pub hop: u8,
    /// The master's sleep clock accuracy, as Table 2.2's index: 0 is 251 to 500 ppm, 7 is 0 to 20.
    pub sca: u8,
}

/// The worst drift of each SCA field's range, in ppm.
pub const SCA_PPM: [u16; 8] = [500, 250, 150, 100, 75, 50, 30, 20];

fn address(bytes: &[u8], random: bool) -> Address {
    let mut b = [0; 6];
    b.copy_from_slice(&bytes[..6]);
    Address::new(b, random)
}

impl<'a> AdvPdu<'a> {
    /// Takes an advertising channel PDU apart, header and all, or None if it's malformed or of a type this
    /// doesn't know. Its length is the header's, which the radio may have written more after.
    pub fn parse(pdu: &'a [u8]) -> Option<Self> {
        if pdu.len() < 2 {
            return None;
        }
        let (h, len) = (pdu[0], pdu[1] as usize);
        if pdu.len() < 2 + len || len > 37 {
            return None;
        }
        let p = &pdu[2..2 + len];
        let tx_add = h & 0x40 != 0;
        let rx_add = h & 0x80 != 0;
        let chsel = h & 0x20 != 0;
        let kind = AdvType::from_bits(h & 0x0f)?;
        Some(match kind {
            AdvType::AdvInd | AdvType::AdvNonconnInd | AdvType::AdvScanInd => {
                if len < 6 {
                    return None;
                }
                Self::Adv {
                    kind,
                    adv: address(p, tx_add),
                    data: &p[6..],
                    chsel,
                }
            }
            AdvType::AdvDirectInd => {
                if len != 12 {
                    return None;
                }
                Self::Direct {
                    adv: address(p, tx_add),
                    target: address(&p[6..], rx_add),
                    chsel,
                }
            }
            AdvType::ScanReq => {
                if len != 12 {
                    return None;
                }
                Self::ScanReq {
                    scanner: address(p, tx_add),
                    adv: address(&p[6..], rx_add),
                }
            }
            AdvType::ScanRsp => {
                if len < 6 {
                    return None;
                }
                Self::ScanRsp {
                    adv: address(p, tx_add),
                    data: &p[6..],
                }
            }
            AdvType::ConnectInd => {
                if len != 34 {
                    return None;
                }
                let d = &p[12..];
                let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
                let mut channel_map = [0; 5];
                channel_map.copy_from_slice(&d[16..21]);
                Self::ConnectInd {
                    initiator: address(p, tx_add),
                    adv: address(&p[6..], rx_add),
                    ll: ConnectParams {
                        access_address: u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
                        crc_init: u32::from_le_bytes([d[4], d[5], d[6], 0]),
                        win_size: d[7],
                        win_offset: u16_at(8),
                        interval: u16_at(10),
                        latency: u16_at(12),
                        timeout: u16_at(14),
                        channel_map,
                        hop: d[21] & 0x1f,
                        sca: d[21] >> 5,
                    },
                    chsel,
                }
            }
        })
    }

    /// Writes the PDU, header first, into `out`, returning its length. `out` has room for the longest.
    pub fn write(&self, out: &mut [u8; MAX_PDU]) -> usize {
        let header;
        let mut len = 0usize;
        let mut put = |bytes: &[u8], len: &mut usize| {
            out[2 + *len..2 + *len + bytes.len()].copy_from_slice(bytes);
            *len += bytes.len();
        };
        match *self {
            Self::Adv { kind, adv, data, chsel } => {
                header = kind as u8 | (adv.random as u8) << 6 | (chsel as u8) << 5;
                put(&adv.bytes, &mut len);
                put(&data[..data.len().min(MAX_ADV_DATA)], &mut len);
            }
            Self::Direct { adv, target, chsel } => {
                header = AdvType::AdvDirectInd as u8
                    | (adv.random as u8) << 6
                    | (target.random as u8) << 7
                    | (chsel as u8) << 5;
                put(&adv.bytes, &mut len);
                put(&target.bytes, &mut len);
            }
            Self::ScanReq { scanner, adv } => {
                header = AdvType::ScanReq as u8 | (scanner.random as u8) << 6 | (adv.random as u8) << 7;
                put(&scanner.bytes, &mut len);
                put(&adv.bytes, &mut len);
            }
            Self::ScanRsp { adv, data } => {
                header = AdvType::ScanRsp as u8 | (adv.random as u8) << 6;
                put(&adv.bytes, &mut len);
                put(&data[..data.len().min(MAX_ADV_DATA)], &mut len);
            }
            Self::ConnectInd {
                initiator,
                adv,
                ll,
                chsel,
            } => {
                header = AdvType::ConnectInd as u8
                    | (initiator.random as u8) << 6
                    | (adv.random as u8) << 7
                    | (chsel as u8) << 5;
                put(&initiator.bytes, &mut len);
                put(&adv.bytes, &mut len);
                put(&ll.access_address.to_le_bytes(), &mut len);
                put(&ll.crc_init.to_le_bytes()[..3], &mut len);
                put(&[ll.win_size], &mut len);
                put(&ll.win_offset.to_le_bytes(), &mut len);
                put(&ll.interval.to_le_bytes(), &mut len);
                put(&ll.latency.to_le_bytes(), &mut len);
                put(&ll.timeout.to_le_bytes(), &mut len);
                put(&ll.channel_map, &mut len);
                put(&[ll.hop & 0x1f | ll.sca << 5], &mut len);
            }
        }
        out[0] = header;
        out[1] = len as u8;
        2 + len
    }
}

/// A data channel PDU's LLID.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Llid {
    /// The continuation of an L2CAP message, or an empty PDU.
    Continuation = 1,
    /// The start of an L2CAP message, or the whole of one.
    Start = 2,
    Control = 3,
}

/// A data channel PDU's header: Vol 6 Part B 2.4.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DataHeader {
    pub llid: u8,
    pub nesn: bool,
    pub sn: bool,
    pub md: bool,
    pub len: u8,
}

impl DataHeader {
    pub fn parse(pdu: &[u8]) -> Option<Self> {
        if pdu.len() < 2 {
            return None;
        }
        let h = pdu[0];
        Some(Self {
            llid: h & 3,
            nesn: h & 4 != 0,
            sn: h & 8 != 0,
            md: h & 0x10 != 0,
            len: pdu[1],
        })
    }

    pub fn first_byte(self) -> u8 {
        self.llid & 3 | (self.nesn as u8) << 2 | (self.sn as u8) << 3 | (self.md as u8) << 4
    }
}

/// LL control PDUs' opcodes, Vol 6 Part B 2.4.2.
pub mod op {
    pub const CONNECTION_UPDATE_IND: u8 = 0x00;
    pub const CHANNEL_MAP_IND: u8 = 0x01;
    pub const TERMINATE_IND: u8 = 0x02;
    pub const ENC_REQ: u8 = 0x03;
    pub const ENC_RSP: u8 = 0x04;
    pub const START_ENC_REQ: u8 = 0x05;
    pub const START_ENC_RSP: u8 = 0x06;
    pub const UNKNOWN_RSP: u8 = 0x07;
    pub const FEATURE_REQ: u8 = 0x08;
    pub const FEATURE_RSP: u8 = 0x09;
    pub const PAUSE_ENC_REQ: u8 = 0x0a;
    pub const PAUSE_ENC_RSP: u8 = 0x0b;
    pub const VERSION_IND: u8 = 0x0c;
    pub const REJECT_IND: u8 = 0x0d;
    pub const PERIPHERAL_FEATURE_REQ: u8 = 0x0e;
    pub const CONNECTION_PARAM_REQ: u8 = 0x0f;
    pub const REJECT_EXT_IND: u8 = 0x11;
    pub const PING_REQ: u8 = 0x12;
    pub const PING_RSP: u8 = 0x13;
    pub const LENGTH_REQ: u8 = 0x14;
}

/// The LL feature bits this link layer has, Vol 6 Part B 4.6: encryption, if it's built, channel selection
/// algorithm #2, and the peripheral-initiated feature exchange, which is only an answer.
pub mod feature {
    pub const LE_ENCRYPTION: u64 = 1 << 0;
    pub const PERIPHERAL_FEATURE_EXCHANGE: u64 = 1 << 3;
    pub const LE_PING: u64 = 1 << 4;
    pub const CHANNEL_SELECTION_2: u64 = 1 << 14;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_ind_round_trips() {
        let ll = ConnectParams {
            access_address: 0x5065_a1b2,
            crc_init: 0x12_3456,
            win_size: 2,
            win_offset: 3,
            interval: 24,
            latency: 0,
            timeout: 400,
            channel_map: [0xff, 0xff, 0xff, 0xff, 0x1f],
            hop: 9,
            sca: 5,
        };
        let pdu = AdvPdu::ConnectInd {
            initiator: Address::new([1, 2, 3, 4, 5, 0xc6], true),
            adv: Address::new([6, 5, 4, 3, 2, 1], false),
            ll,
            chsel: true,
        };
        let mut out = [0; MAX_PDU];
        let len = pdu.write(&mut out);
        assert_eq!(len, 36);
        assert_eq!(out[0], 0x65);
        assert_eq!(AdvPdu::parse(&out[..len]), Some(pdu));
    }

    #[test]
    fn zephyrs_advertisement_parses() {
        // What Renode's own fake packet is: an ADV_IND from C0:00:AA:BB:CC:DD with flags and three UUIDs.
        let pdu = [
            0x60, 0x11, 0xff, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x02, 0x01, 0x06, 0x07, 0x03, 0x0d, 0x18, 0x0f, 0x18, 0x0a,
            0x18,
        ];
        match AdvPdu::parse(&pdu) {
            Some(AdvPdu::Adv {
                kind: AdvType::AdvInd,
                adv,
                data,
                chsel: true,
            }) => {
                assert!(adv.random);
                assert_eq!(data.len(), 11);
            }
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn malformed_pdus_are_refused() {
        assert_eq!(
            AdvPdu::parse(&[0x03, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            None,
            "SCAN_REQ one short"
        );
        assert_eq!(AdvPdu::parse(&[0x00, 40]), None, "longer than any advertising PDU");
        assert_eq!(AdvPdu::parse(&[0x00, 6, 1, 2, 3]), None, "shorter than its header says");
        assert_eq!(
            AdvPdu::parse(&[0x07, 6, 1, 2, 3, 4, 5, 6]),
            None,
            "ADV_EXT_IND isn't legacy"
        );
    }

    #[test]
    fn data_header_bits() {
        let h = DataHeader {
            llid: 2,
            nesn: true,
            sn: false,
            md: true,
            len: 5,
        };
        assert_eq!(h.first_byte(), 0x16);
        assert_eq!(DataHeader::parse(&[0x16, 5]), Some(h));
    }
}
