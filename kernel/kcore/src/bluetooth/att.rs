//! ATT's PDUs, Vol 3 Part F 3.4: their opcodes, error codes, and the client's side of them, requests made and
//! responses taken apart. The server's side is [`super::gatt::Server`].

use super::{Buf, Uuid};

/// The ATT_MTU every connection starts with.
pub const DEFAULT_MTU: u16 = 23;
/// The largest ATT_MTU here, which an exchange asks for and a server offers.
pub const MAX_MTU: u16 = 65;

pub type Pdu = Buf<{ MAX_MTU as usize }>;

pub mod op {
    pub const ERROR_RSP: u8 = 0x01;
    pub const EXCHANGE_MTU_REQ: u8 = 0x02;
    pub const EXCHANGE_MTU_RSP: u8 = 0x03;
    pub const FIND_INFORMATION_REQ: u8 = 0x04;
    pub const FIND_INFORMATION_RSP: u8 = 0x05;
    pub const FIND_BY_TYPE_VALUE_REQ: u8 = 0x06;
    pub const FIND_BY_TYPE_VALUE_RSP: u8 = 0x07;
    pub const READ_BY_TYPE_REQ: u8 = 0x08;
    pub const READ_BY_TYPE_RSP: u8 = 0x09;
    pub const READ_REQ: u8 = 0x0a;
    pub const READ_RSP: u8 = 0x0b;
    pub const READ_BLOB_REQ: u8 = 0x0c;
    pub const READ_BLOB_RSP: u8 = 0x0d;
    pub const READ_BY_GROUP_TYPE_REQ: u8 = 0x10;
    pub const READ_BY_GROUP_TYPE_RSP: u8 = 0x11;
    pub const WRITE_REQ: u8 = 0x12;
    pub const WRITE_RSP: u8 = 0x13;
    pub const HANDLE_VALUE_NTF: u8 = 0x1b;
    pub const HANDLE_VALUE_IND: u8 = 0x1d;
    pub const HANDLE_VALUE_CFM: u8 = 0x1e;
    pub const WRITE_CMD: u8 = 0x52;
    /// Set in a command's opcode: no response, and none for not understanding it either.
    pub const COMMAND_FLAG: u8 = 0x40;
}

/// Error codes, Vol 3 Part F 3.4.1.1, and the one of the Core Specification Supplement that a CCCD has.
pub mod err {
    pub const INVALID_HANDLE: u8 = 0x01;
    pub const READ_NOT_PERMITTED: u8 = 0x02;
    pub const WRITE_NOT_PERMITTED: u8 = 0x03;
    pub const INVALID_PDU: u8 = 0x04;
    pub const REQUEST_NOT_SUPPORTED: u8 = 0x06;
    pub const INVALID_OFFSET: u8 = 0x07;
    pub const ATTRIBUTE_NOT_FOUND: u8 = 0x0a;
    pub const INVALID_ATTRIBUTE_VALUE_LENGTH: u8 = 0x0d;
    pub const UNLIKELY: u8 = 0x0e;
    pub const UNSUPPORTED_GROUP_TYPE: u8 = 0x10;
    pub const CCCD_IMPROPERLY_CONFIGURED: u8 = 0xfd;
}

/// GATT's attribute types, Vol 3 Part G 3.
pub mod uuid {
    pub const PRIMARY_SERVICE: u16 = 0x2800;
    pub const CHARACTERISTIC: u16 = 0x2803;
    pub const CCCD: u16 = 0x2902;
}

pub fn error_rsp(request: u8, handle: u16, code: u8) -> Pdu {
    let mut p = Pdu::new();
    p.push(op::ERROR_RSP);
    p.push(request);
    p.push_u16(handle);
    p.push(code);
    p
}

fn u16_at(p: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([p[i], p[i + 1]])
}

/// A request with a handle range and a UUID: Read By Type, Read By Group Type.
pub fn range_req(opcode: u8, start: u16, end: u16, uuid: Uuid) -> Pdu {
    let mut p = Pdu::new();
    p.push(opcode);
    p.push_u16(start);
    p.push_u16(end);
    let mut u = [0; 16];
    let n = uuid.write_le(&mut u);
    p.extend(&u[..n]);
    p
}

pub fn find_information_req(start: u16, end: u16) -> Pdu {
    let mut p = Pdu::new();
    p.push(op::FIND_INFORMATION_REQ);
    p.push_u16(start);
    p.push_u16(end);
    p
}

/// Find By Type Value for a primary service: how a client finds one by its UUID.
pub fn find_service_req(start: u16, end: u16, service: Uuid) -> Pdu {
    let mut p = Pdu::new();
    p.push(op::FIND_BY_TYPE_VALUE_REQ);
    p.push_u16(start);
    p.push_u16(end);
    p.push_u16(uuid::PRIMARY_SERVICE);
    let mut u = [0; 16];
    let n = service.write_le(&mut u);
    p.extend(&u[..n]);
    p
}

pub fn handle_req(opcode: u8, handle: u16, value: &[u8]) -> Pdu {
    let mut p = Pdu::new();
    p.push(opcode);
    p.push_u16(handle);
    p.extend(value);
    p
}

/// An Error Response's request opcode, handle and code.
pub fn parse_error(p: &[u8]) -> Option<(u8, u16, u8)> {
    (p.len() == 5 && p[0] == op::ERROR_RSP).then(|| (p[1], u16_at(p, 2), p[4]))
}

/// A Find By Type Value Response's handle ranges.
pub fn found_ranges(p: &[u8]) -> impl Iterator<Item = (u16, u16)> + '_ {
    let body = if p.len() >= 5 && (p.len() - 1).is_multiple_of(4) {
        &p[1..]
    } else {
        &[][..]
    };
    body.as_chunks::<4>().0.iter().map(|c| (u16_at(c, 0), u16_at(c, 2)))
}

/// A Read By Type or Read By Group Type Response's entries, each the length its first byte says: their handle and
/// the rest.
pub fn entries(p: &[u8]) -> impl Iterator<Item = (u16, &[u8])> + '_ {
    let len = p.get(1).map_or(0, |&l| usize::from(l));
    let body = if len >= 2 && p.len() >= 2 + len && (p.len() - 2).is_multiple_of(len) {
        &p[2..]
    } else {
        &[][..]
    };
    body.chunks_exact(len.max(1)).map(|c| (u16_at(c, 0), &c[2..]))
}

/// A Find Information Response's handles and UUIDs.
pub fn information(p: &[u8]) -> impl Iterator<Item = (u16, Uuid)> + '_ {
    let size = match p.get(1) {
        Some(1) => 4,
        Some(2) => 18,
        _ => 0,
    };
    let body = if size > 0 && p.len() >= 2 + size && (p.len() - 2).is_multiple_of(size) {
        &p[2..]
    } else {
        &[][..]
    };
    body.chunks_exact(size.max(1))
        .filter_map(|c| Some((u16_at(c, 0), Uuid::from_le(&c[2..])?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn responses_are_taken_apart_and_malformed_ones_give_nothing() {
        assert_eq!(
            found_ranges(&[0x07, 1, 0, 5, 0, 6, 0, 9, 0]).collect::<Vec<_>>(),
            [(1, 5), (6, 9)]
        );
        assert_eq!(found_ranges(&[0x07, 1, 0, 5]).count(), 0);
        let rsp = [0x09, 7, 2, 0, 0x10, 3, 0, 0x37, 0x2a, 5, 0, 0x02, 6, 0, 0x38, 0x2a];
        let e: Vec<_> = entries(&rsp).collect();
        assert_eq!(
            e,
            [(2, &[0x10, 3, 0, 0x37, 0x2a][..]), (5, &[0x02, 6, 0, 0x38, 0x2a][..])]
        );
        assert_eq!(entries(&[0x09, 7, 2, 0, 0x10]).count(), 0, "shorter than its length");
        assert_eq!(entries(&[0x09, 0, 2, 0]).count(), 0, "a length of nothing");
        let info = [0x05, 1, 4, 0, 0x02, 0x29];
        assert_eq!(information(&info).collect::<Vec<_>>(), [(4, Uuid::U16(0x2902))]);
        assert_eq!(information(&[0x05, 3, 4, 0, 2, 0x29]).count(), 0);
        assert_eq!(parse_error(&[1, 0x0a, 3, 0, 0x02]), Some((0x0a, 3, 0x02)));
    }
}
