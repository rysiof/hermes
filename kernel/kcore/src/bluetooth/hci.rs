//! HCI's packets, Vol 4 Part E 5.4: commands from the host, events from the controller, and ACL data both ways.
//! They go between the two as UART transport's (H4) packets would, a type byte and the packet, though within one
//! image, so that a controller of another's, or this one on another chip, could stand in.

use super::Buf;

/// H4's packet types, Vol 4 Part A 2.
pub const COMMAND: u8 = 0x01;
pub const ACL: u8 = 0x02;
pub const EVENT: u8 = 0x04;

/// The commands of Vol 4 Part E 7 that this controller has, by OGF and OCF.
pub mod opcode {
    pub const DISCONNECT: u16 = 0x0406;
    pub const SET_EVENT_MASK: u16 = 0x0c01;
    pub const RESET: u16 = 0x0c03;
    pub const READ_LOCAL_VERSION: u16 = 0x1001;
    pub const READ_LOCAL_FEATURES: u16 = 0x1003;
    pub const READ_BD_ADDR: u16 = 0x1009;
    pub const LE_SET_EVENT_MASK: u16 = 0x2001;
    pub const LE_READ_BUFFER_SIZE: u16 = 0x2002;
    pub const LE_READ_LOCAL_FEATURES: u16 = 0x2003;
    pub const LE_SET_RANDOM_ADDRESS: u16 = 0x2005;
    pub const LE_SET_ADV_PARAMS: u16 = 0x2006;
    pub const LE_READ_ADV_TX_POWER: u16 = 0x2007;
    pub const LE_SET_ADV_DATA: u16 = 0x2008;
    pub const LE_SET_SCAN_RSP_DATA: u16 = 0x2009;
    pub const LE_SET_ADV_ENABLE: u16 = 0x200a;
    pub const LE_SET_SCAN_PARAMS: u16 = 0x200b;
    pub const LE_SET_SCAN_ENABLE: u16 = 0x200c;
    pub const LE_CREATE_CONNECTION: u16 = 0x200d;
    pub const LE_CREATE_CONNECTION_CANCEL: u16 = 0x200e;
    pub const LE_CONNECTION_UPDATE: u16 = 0x2013;
    pub const LE_SET_HOST_CHANNEL_CLASSIFICATION: u16 = 0x2014;
    pub const LE_READ_CHANNEL_MAP: u16 = 0x2015;
    pub const LE_START_ENCRYPTION: u16 = 0x2019;
    pub const LE_LTK_REQUEST_REPLY: u16 = 0x201a;
    pub const LE_LTK_REQUEST_NEGATIVE_REPLY: u16 = 0x201b;
}

/// Event codes, Vol 4 Part E 7.7.
pub mod event {
    pub const DISCONNECTION_COMPLETE: u8 = 0x05;
    pub const ENCRYPTION_CHANGE: u8 = 0x08;
    pub const COMMAND_COMPLETE: u8 = 0x0e;
    pub const COMMAND_STATUS: u8 = 0x0f;
    pub const NUMBER_OF_COMPLETED_PACKETS: u8 = 0x13;
    pub const KEY_REFRESH_COMPLETE: u8 = 0x30;
    pub const LE_META: u8 = 0x3e;
}

/// LE Meta events' subevent codes, Vol 4 Part E 7.7.65.
pub mod le_event {
    pub const CONNECTION_COMPLETE: u8 = 0x01;
    pub const ADVERTISING_REPORT: u8 = 0x02;
    pub const CONNECTION_UPDATE_COMPLETE: u8 = 0x03;
    pub const LTK_REQUEST: u8 = 0x05;
    pub const CHANNEL_SELECTION_ALGORITHM: u8 = 0x14;
}

/// Status codes, Vol 1 Part F: those the link layer doesn't already have.
pub mod status {
    pub const SUCCESS: u8 = 0x00;
    pub const UNKNOWN_COMMAND: u8 = 0x01;
    pub const UNACCEPTABLE_CONNECTION_PARAMETERS: u8 = 0x3b;
}

/// ACL data's packet boundary flag, Vol 4 Part E 5.4.2.
pub mod pb {
    pub const FIRST_NON_FLUSHABLE: u8 = 0b00;
    pub const CONTINUING: u8 = 0b01;
    pub const FIRST_FLUSHABLE: u8 = 0b10;
}

/// The longest HCI packet here: an event's 255 bytes of parameters, and its header.
pub const MAX_PACKET: usize = 2 + 255;

pub type Packet = Buf<MAX_PACKET>;

/// A command packet, with no H4 type byte.
pub fn command(opcode: u16, params: &[u8]) -> Packet {
    let mut p = Packet::new();
    p.push_u16(opcode);
    p.push(params.len() as u8);
    p.extend(params);
    p
}

/// A command's opcode and parameters, if it's whole.
pub fn parse_command(packet: &[u8]) -> Option<(u16, &[u8])> {
    let (&[lo, hi, len], params) = packet.split_first_chunk::<3>()?;
    (params.len() == usize::from(len)).then_some((u16::from_le_bytes([lo, hi]), params))
}

pub fn event(code: u8, params: &[u8]) -> Packet {
    let mut p = Packet::new();
    p.push(code);
    p.push(params.len() as u8);
    p.extend(params);
    p
}

/// An event's code and parameters, if it's whole.
pub fn parse_event(packet: &[u8]) -> Option<(u8, &[u8])> {
    let (&[code, len], params) = packet.split_first_chunk::<2>()?;
    (params.len() == usize::from(len)).then_some((code, params))
}

/// An ACL data packet: a handle, its packet boundary flag, and the data.
pub fn acl(handle: u16, pb: u8, data: &[u8]) -> Packet {
    let mut p = Packet::new();
    p.push_u16(handle & 0x0fff | u16::from(pb) << 12);
    p.push_u16(data.len() as u16);
    p.extend(data);
    p
}

/// An ACL packet's handle, packet boundary flag and data, if it's whole.
pub fn parse_acl(packet: &[u8]) -> Option<(u16, u8, &[u8])> {
    let (&[h0, h1, l0, l1], data) = packet.split_first_chunk::<4>()?;
    let header = u16::from_le_bytes([h0, h1]);
    (data.len() == usize::from(u16::from_le_bytes([l0, l1]))).then_some((
        header & 0x0fff,
        (header >> 12) as u8 & 3,
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip() {
        let c = command(opcode::LE_SET_ADV_ENABLE, &[1]);
        assert_eq!(c.as_slice(), &[0x0a, 0x20, 1, 1]);
        assert_eq!(
            parse_command(c.as_slice()),
            Some((opcode::LE_SET_ADV_ENABLE, &[1u8][..]))
        );
        let e = event(event::COMMAND_COMPLETE, &[1, 0x03, 0x0c, 0]);
        assert_eq!(
            parse_event(e.as_slice()),
            Some((event::COMMAND_COMPLETE, &[1u8, 3, 0xc, 0][..]))
        );
        let a = acl(0x0001, pb::FIRST_FLUSHABLE, &[1, 2, 3]);
        assert_eq!(a.as_slice(), &[0x01, 0x20, 3, 0, 1, 2, 3]);
        assert_eq!(
            parse_acl(a.as_slice()),
            Some((1, pb::FIRST_FLUSHABLE, &[1u8, 2, 3][..]))
        );
    }

    #[test]
    fn truncated_packets_are_refused() {
        assert_eq!(parse_command(&[0x0a, 0x20, 2, 1]), None);
        assert_eq!(parse_event(&[0x0e]), None);
        assert_eq!(parse_acl(&[0x01, 0x20, 3, 0, 1, 2]), None);
    }
}
