//! A GATT server, Vol 3 Part G, answering ATT's requests from a database laid out from a description: for each
//! service its declaration, and for each characteristic its declaration, its value, and a CCCD if it notifies or
//! indicates, in that order, from handle 1. The description is static; values and each CCCD are kept here.

use super::att::{self, Pdu, err, op};
use super::{Buf, Uuid};

/// Characteristic properties, Vol 3 Part G 3.3.1.1.
pub const READ: u8 = 0x02;
pub const WRITE_WITHOUT_RESPONSE: u8 = 0x04;
pub const WRITE: u8 = 0x08;
pub const NOTIFY: u8 = 0x10;
pub const INDICATE: u8 = 0x20;

/// The longest value a characteristic has here.
pub const MAX_VALUE: usize = 32;
/// How many characteristics a database has, at most.
pub const MAX_CHARACTERISTICS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct Characteristic {
    pub uuid: Uuid,
    pub properties: u8,
    /// Its value until it's written.
    pub initial: &'static [u8],
    /// The longest value a client may write.
    pub max_len: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct Service {
    pub uuid: Uuid,
    pub characteristics: &'static [Characteristic],
}

/// An attribute: which of a description's things it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Attribute {
    Service(usize),
    Declaration(usize),
    Value(usize),
    Cccd(usize),
}

/// What a client did that the application hears of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ServerEvent {
    /// A characteristic's value was written: its value handle.
    Written { handle: u16 },
    /// A CCCD was written: the characteristic's value handle, and whether it's for notifications and indications.
    Subscribed { handle: u16, notify: bool, indicate: bool },
    /// An indication was confirmed.
    Confirmed,
}

pub struct Server {
    services: &'static [Service],
    values: [Buf<MAX_VALUE>; MAX_CHARACTERISTICS],
    cccd: [u16; MAX_CHARACTERISTICS],
    /// The connection's ATT_MTU.
    pub mtu: u16,
}

/// Every attribute, in order, with its handle and the characteristic it's part of.
struct Layout {
    services: &'static [Service],
    service: usize,
    /// Which characteristic of the service is next, and which of its attributes: 0 the service's own
    /// declaration, then 1, 2 and 3 for a characteristic's declaration, value and CCCD.
    characteristic: usize,
    part: u8,
    handle: u16,
    /// The characteristic's index across all services.
    index: usize,
}

fn layout(services: &'static [Service]) -> Layout {
    Layout {
        services,
        service: 0,
        characteristic: 0,
        part: 0,
        handle: 0,
        index: 0,
    }
}

impl Iterator for Layout {
    type Item = (u16, Attribute, Option<&'static Characteristic>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let service = self.services.get(self.service)?;
            if self.part == 0 {
                self.part = 1;
                self.handle += 1;
                return Some((self.handle, Attribute::Service(self.service), None));
            }
            let Some(c) = service.characteristics.get(self.characteristic) else {
                self.service += 1;
                self.characteristic = 0;
                self.part = 0;
                continue;
            };
            let i = self.index;
            let attribute = match self.part {
                1 => Some(Attribute::Declaration(i)),
                2 => Some(Attribute::Value(i)),
                _ => (c.properties & (NOTIFY | INDICATE) != 0).then_some(Attribute::Cccd(i)),
            };
            if self.part == 3 {
                self.part = 1;
                self.characteristic += 1;
                self.index += 1;
            } else {
                self.part += 1;
            }
            if let Some(attribute) = attribute {
                self.handle += 1;
                return Some((self.handle, attribute, Some(c)));
            }
        }
    }
}

impl Server {
    pub fn new(services: &'static [Service]) -> Self {
        let mut s = Self {
            services,
            values: [Buf::new(); MAX_CHARACTERISTICS],
            cccd: [0; MAX_CHARACTERISTICS],
            mtu: att::DEFAULT_MTU,
        };
        for (_, attribute, c) in layout(services) {
            if let (Attribute::Value(i), Some(c)) = (attribute, c)
                && i < MAX_CHARACTERISTICS
            {
                s.values[i] = Buf::from_slice(&c.initial[..c.initial.len().min(MAX_VALUE)]).unwrap_or_default();
            }
        }
        s
    }

    /// A new connection: no one's subscribed, and the MTU's the default.
    pub fn reset(&mut self) {
        self.cccd = [0; MAX_CHARACTERISTICS];
        self.mtu = att::DEFAULT_MTU;
    }

    /// What's each client's own, its CCCDs and its ATT_MTU, swapped with `session`: the host keeps one for each
    /// connection, and the server has the one it's answering. The values are everyone's. §7.67.
    pub fn swap_session(&mut self, session: &mut Session) {
        core::mem::swap(&mut self.cccd, &mut session.cccd);
        core::mem::swap(&mut self.mtu, &mut session.mtu);
    }
}

/// One client's CCCDs and ATT_MTU, kept while the server answers another's.
#[derive(Clone, Copy, Debug)]
pub struct Session {
    cccd: [u16; MAX_CHARACTERISTICS],
    mtu: u16,
}

impl Session {
    pub const NEW: Self = Self {
        cccd: [0; MAX_CHARACTERISTICS],
        mtu: att::DEFAULT_MTU,
    };
}

impl Server {
    fn find(&self, handle: u16) -> Option<(Attribute, Option<&'static Characteristic>)> {
        layout(self.services)
            .find(|&(h, _, _)| h == handle)
            .map(|(_, a, c)| (a, c))
    }

    /// The value handle of a service's characteristic, by their UUIDs.
    pub fn handle_of(&self, service: Uuid, characteristic: Uuid) -> Option<u16> {
        let s = self.services.iter().position(|s| s.uuid == service)?;
        let mut in_service = false;
        layout(self.services).find_map(|(h, a, c)| {
            match a {
                Attribute::Service(i) => in_service = i == s,
                Attribute::Value(_) if in_service && c.is_some_and(|c| c.uuid == characteristic) => return Some(h),
                _ => {}
            }
            None
        })
    }

    fn index_of_value(&self, handle: u16) -> Option<usize> {
        match self.find(handle)? {
            (Attribute::Value(i), _) => Some(i),
            _ => None,
        }
    }

    pub fn value(&self, handle: u16) -> Option<&[u8]> {
        self.index_of_value(handle).map(|i| self.values[i].as_slice())
    }

    /// Sets a characteristic's value, as the application does before notifying.
    pub fn set_value(&mut self, handle: u16, value: &[u8]) -> bool {
        match self.index_of_value(handle) {
            Some(i) if value.len() <= MAX_VALUE => {
                self.values[i] = Buf::from_slice(value).unwrap_or_default();
                true
            }
            _ => false,
        }
    }

    /// Whether the client's asked for notifications (bit 0) or indications (bit 1) of a value handle.
    pub fn subscribed(&self, handle: u16) -> u16 {
        self.index_of_value(handle).map_or(0, |i| self.cccd[i])
    }

    /// The attribute's type and value.
    fn read(&self, attribute: Attribute, c: Option<&Characteristic>, handle: u16) -> (Uuid, Buf<MAX_VALUE>) {
        let mut v = Buf::new();
        match (attribute, c) {
            (Attribute::Service(s), _) => {
                let mut u = [0; 16];
                let n = self.services[s].uuid.write_le(&mut u);
                v.extend(&u[..n]);
                (Uuid::U16(att::uuid::PRIMARY_SERVICE), v)
            }
            (Attribute::Declaration(_), Some(c)) => {
                v.push(c.properties);
                v.push_u16(handle + 1);
                let mut u = [0; 16];
                let n = c.uuid.write_le(&mut u);
                v.extend(&u[..n]);
                (Uuid::U16(att::uuid::CHARACTERISTIC), v)
            }
            (Attribute::Value(i), Some(c)) => (c.uuid, self.values[i]),
            (Attribute::Cccd(i), _) => {
                v.push_u16(self.cccd[i]);
                (Uuid::U16(att::uuid::CCCD), v)
            }
            _ => (Uuid::U16(0), v),
        }
    }

    fn readable(attribute: Attribute, c: Option<&Characteristic>) -> bool {
        !matches!(attribute, Attribute::Value(_)) || c.is_some_and(|c| c.properties & READ != 0)
    }

    /// The end of the service a handle's in.
    fn group_end(&self, service_handle: u16) -> u16 {
        let mut end = service_handle;
        for (h, a, _) in layout(self.services)
            .skip_while(|&(h, _, _)| h != service_handle)
            .skip(1)
        {
            if matches!(a, Attribute::Service(_)) {
                break;
            }
            end = h;
        }
        end
    }

    /// Answers a request, or does a command, returning the response if there is one, and what the application
    /// should hear of. Vol 3 Part F 3.4.
    pub fn request(&mut self, pdu: &[u8]) -> (Option<Pdu>, Option<ServerEvent>) {
        let Some(&opcode) = pdu.first() else {
            return (None, None);
        };
        let p = &pdu[1..];
        let fail = |handle: u16, code: u8| (Some(att::error_rsp(opcode, handle, code)), None);
        let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
        // Requests with a handle range all start with it, and need it to make sense.
        let range = |len_ok: bool| -> Result<(u16, u16), (Option<Pdu>, Option<ServerEvent>)> {
            if !len_ok || p.len() < 4 {
                return Err(fail(0, err::INVALID_PDU));
            }
            let (start, end) = (u16_at(0), u16_at(2));
            if start == 0 || start > end {
                return Err(fail(start, err::INVALID_HANDLE));
            }
            Ok((start, end))
        };
        let mtu = usize::from(self.mtu);
        match opcode {
            op::EXCHANGE_MTU_REQ => {
                if p.len() != 2 {
                    return fail(0, err::INVALID_PDU);
                }
                let client = u16_at(0).max(att::DEFAULT_MTU);
                self.mtu = client.min(att::MAX_MTU);
                let mut r = Pdu::new();
                r.push(op::EXCHANGE_MTU_RSP);
                r.push_u16(att::MAX_MTU);
                (Some(r), None)
            }
            op::FIND_INFORMATION_REQ => {
                let (start, end) = match range(p.len() == 4) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let mut r = Pdu::new();
                r.push(op::FIND_INFORMATION_RSP);
                r.push(0);
                let mut size = 0;
                for (h, a, c) in layout(self.services).filter(|&(h, _, _)| (start..=end).contains(&h)) {
                    let (uuid, _) = self.read(a, c, h);
                    if size == 0 {
                        size = uuid.len();
                        r.data[1] = if size == 2 { 1 } else { 2 };
                    }
                    if uuid.len() != size || r.len + 2 + size > mtu {
                        break;
                    }
                    r.push_u16(h);
                    let mut u = [0; 16];
                    uuid.write_le(&mut u);
                    r.extend(&u[..size]);
                }
                if size == 0 {
                    fail(start, err::ATTRIBUTE_NOT_FOUND)
                } else {
                    (Some(r), None)
                }
            }
            op::FIND_BY_TYPE_VALUE_REQ => {
                let (start, end) = match range(p.len() >= 6) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let (kind, value) = (Uuid::U16(u16_at(4)), &p[6..]);
                let mut r = Pdu::new();
                r.push(op::FIND_BY_TYPE_VALUE_RSP);
                for (h, a, c) in layout(self.services).filter(|&(h, _, _)| (start..=end).contains(&h)) {
                    let (t, v) = self.read(a, c, h);
                    if t != kind || v.as_slice() != value {
                        continue;
                    }
                    if r.len + 4 > mtu {
                        break;
                    }
                    r.push_u16(h);
                    r.push_u16(if matches!(a, Attribute::Service(_)) {
                        self.group_end(h)
                    } else {
                        h
                    });
                }
                if r.len == 1 {
                    fail(start, err::ATTRIBUTE_NOT_FOUND)
                } else {
                    (Some(r), None)
                }
            }
            op::READ_BY_TYPE_REQ | op::READ_BY_GROUP_TYPE_REQ => {
                let (start, end) = match range(p.len() == 6 || p.len() == 20) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                let Some(kind) = Uuid::from_le(&p[4..]) else {
                    return fail(start, err::INVALID_PDU);
                };
                let group = opcode == op::READ_BY_GROUP_TYPE_REQ;
                if group && kind != Uuid::U16(att::uuid::PRIMARY_SERVICE) {
                    return fail(start, err::UNSUPPORTED_GROUP_TYPE);
                }
                let mut r = Pdu::new();
                r.push(opcode + 1);
                r.push(0);
                let mut entry = 0;
                for (h, a, c) in layout(self.services).filter(|&(h, _, _)| (start..=end).contains(&h)) {
                    let (t, v) = self.read(a, c, h);
                    if t != kind {
                        continue;
                    }
                    if entry == 0 && !Self::readable(a, c) {
                        return fail(h, err::READ_NOT_PERMITTED);
                    }
                    let head = if group { 4 } else { 2 };
                    // Values longer than fit are cut short, to what the MTU allows of one, and at most 253 bytes.
                    let len = v.len.min(mtu - 2 - head).min(255 - head);
                    if entry == 0 {
                        entry = head + len;
                        r.data[1] = entry as u8;
                    }
                    if head + len != entry || r.len + entry > mtu || !Self::readable(a, c) {
                        break;
                    }
                    r.push_u16(h);
                    if group {
                        r.push_u16(self.group_end(h));
                    }
                    r.extend(&v.as_slice()[..len]);
                }
                if entry == 0 {
                    fail(start, err::ATTRIBUTE_NOT_FOUND)
                } else {
                    (Some(r), None)
                }
            }
            op::READ_REQ | op::READ_BLOB_REQ => {
                let blob = opcode == op::READ_BLOB_REQ;
                if p.len() != if blob { 4 } else { 2 } {
                    return fail(0, err::INVALID_PDU);
                }
                let handle = u16_at(0);
                let Some((a, c)) = self.find(handle) else {
                    return fail(handle, err::INVALID_HANDLE);
                };
                if !Self::readable(a, c) {
                    return fail(handle, err::READ_NOT_PERMITTED);
                }
                let (_, v) = self.read(a, c, handle);
                let offset = if blob { usize::from(u16_at(2)) } else { 0 };
                if offset > v.len {
                    return fail(handle, err::INVALID_OFFSET);
                }
                let mut r = Pdu::new();
                r.push(opcode + 1);
                let rest = &v.as_slice()[offset..];
                r.extend(&rest[..rest.len().min(mtu - 1)]);
                (Some(r), None)
            }
            op::WRITE_REQ | op::WRITE_CMD => {
                let command = opcode == op::WRITE_CMD;
                if p.len() < 2 {
                    return if command {
                        (None, None)
                    } else {
                        fail(0, err::INVALID_PDU)
                    };
                }
                let (handle, value) = (u16_at(0), &p[2..]);
                let result = self.write(handle, value, command);
                match (result, command) {
                    (Ok(e), true) => (None, Some(e)),
                    (Err(_), true) => (None, None),
                    (Ok(e), false) => (Pdu::from_slice(&[op::WRITE_RSP]), Some(e)),
                    (Err(code), false) => fail(handle, code),
                }
            }
            op::HANDLE_VALUE_CFM => (None, Some(ServerEvent::Confirmed)),
            _ if opcode & op::COMMAND_FLAG != 0 => (None, None),
            // Responses and notifications are the client's, and anything else isn't known.
            op::ERROR_RSP
            | op::EXCHANGE_MTU_RSP
            | op::FIND_INFORMATION_RSP
            | op::FIND_BY_TYPE_VALUE_RSP
            | op::READ_BY_TYPE_RSP
            | op::READ_RSP
            | op::READ_BLOB_RSP
            | op::READ_BY_GROUP_TYPE_RSP
            | op::WRITE_RSP
            | op::HANDLE_VALUE_NTF
            | op::HANDLE_VALUE_IND => (None, None),
            _ => fail(0, err::REQUEST_NOT_SUPPORTED),
        }
    }

    fn write(&mut self, handle: u16, value: &[u8], command: bool) -> Result<ServerEvent, u8> {
        let Some((a, c)) = self.find(handle) else {
            return Err(err::INVALID_HANDLE);
        };
        match (a, c) {
            (Attribute::Value(i), Some(c)) => {
                let allowed = if command { WRITE_WITHOUT_RESPONSE } else { WRITE };
                if c.properties & allowed == 0 {
                    return Err(err::WRITE_NOT_PERMITTED);
                }
                if value.len() > usize::from(c.max_len).min(MAX_VALUE) {
                    return Err(err::INVALID_ATTRIBUTE_VALUE_LENGTH);
                }
                self.values[i] = Buf::from_slice(value).unwrap_or_default();
                Ok(ServerEvent::Written { handle })
            }
            (Attribute::Cccd(i), Some(c)) => {
                if value.len() != 2 {
                    return Err(err::INVALID_ATTRIBUTE_VALUE_LENGTH);
                }
                let bits = u16::from_le_bytes([value[0], value[1]]);
                let notify = bits & 1 != 0;
                let indicate = bits & 2 != 0;
                if bits & !3 != 0
                    || (notify && c.properties & NOTIFY == 0)
                    || (indicate && c.properties & INDICATE == 0)
                {
                    return Err(err::CCCD_IMPROPERLY_CONFIGURED);
                }
                self.cccd[i] = bits;
                Ok(ServerEvent::Subscribed {
                    handle: handle - 1,
                    notify,
                    indicate,
                })
            }
            _ => Err(err::WRITE_NOT_PERMITTED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const HRS: Uuid = Uuid::U16(0x180d);
    const DIS: Uuid = Uuid::U16(0x180a);
    static HEART: [Characteristic; 3] = [
        Characteristic {
            uuid: Uuid::U16(0x2a37),
            properties: NOTIFY,
            initial: &[0, 70],
            max_len: 0,
        },
        Characteristic {
            uuid: Uuid::U16(0x2a38),
            properties: READ,
            initial: &[1],
            max_len: 0,
        },
        Characteristic {
            uuid: Uuid::U16(0x2a39),
            properties: WRITE,
            initial: &[],
            max_len: 1,
        },
    ];
    static INFO: [Characteristic; 1] = [Characteristic {
        uuid: Uuid::U128([0x11; 16]),
        properties: READ | INDICATE | WRITE_WITHOUT_RESPONSE,
        initial: b"Hermes, a long name to read",
        max_len: 30,
    }];
    static DB: [Service; 2] = [
        Service {
            uuid: HRS,
            characteristics: &HEART,
        },
        Service {
            uuid: DIS,
            characteristics: &INFO,
        },
    ];

    // Handles: 1 HRS, 2 decl, 3 0x2a37, 4 its CCCD, 5 decl, 6 0x2a38, 7 decl, 8 0x2a39, 9 DIS, 10 decl, 11 value,
    // 12 its CCCD.

    fn ask(s: &mut Server, pdu: &[u8]) -> Vec<u8> {
        s.request(pdu).0.map(|r| r.as_slice().to_vec()).unwrap_or_default()
    }

    #[test]
    fn the_database_is_laid_out_in_order() {
        let s = Server::new(&DB);
        assert_eq!(s.handle_of(HRS, Uuid::U16(0x2a37)), Some(3));
        assert_eq!(s.handle_of(HRS, Uuid::U16(0x2a39)), Some(8));
        assert_eq!(s.handle_of(DIS, Uuid::U128([0x11; 16])), Some(11));
        assert_eq!(s.handle_of(DIS, Uuid::U16(0x2a37)), None);
        assert_eq!(s.value(6), Some(&[1u8][..]));
    }

    #[test]
    fn primary_services_are_found_by_group_and_by_uuid() {
        let mut s = Server::new(&DB);
        assert_eq!(
            ask(&mut s, &[0x10, 1, 0, 0xff, 0xff, 0x00, 0x28]),
            [0x11, 6, 1, 0, 8, 0, 0x0d, 0x18, 9, 0, 12, 0, 0x0a, 0x18]
        );
        assert_eq!(
            ask(&mut s, &[0x06, 1, 0, 0xff, 0xff, 0x00, 0x28, 0x0a, 0x18]),
            [0x07, 9, 0, 12, 0]
        );
        assert_eq!(
            ask(&mut s, &[0x06, 1, 0, 0xff, 0xff, 0x00, 0x28, 0x0f, 0x18]),
            [0x01, 0x06, 1, 0, err::ATTRIBUTE_NOT_FOUND]
        );
        assert_eq!(
            ask(&mut s, &[0x10, 1, 0, 0xff, 0xff, 0x03, 0x28]),
            [0x01, 0x10, 1, 0, err::UNSUPPORTED_GROUP_TYPE]
        );
    }

    #[test]
    fn characteristics_and_descriptors_are_discovered() {
        let mut s = Server::new(&DB);
        assert_eq!(
            ask(&mut s, &[0x08, 1, 0, 8, 0, 0x03, 0x28]),
            [
                0x09, 7, 2, 0, NOTIFY, 3, 0, 0x37, 0x2a, 5, 0, READ, 6, 0, 0x38, 0x2a, 7, 0, WRITE, 8, 0, 0x39, 0x2a
            ]
        );
        assert_eq!(ask(&mut s, &[0x04, 4, 0, 4, 0]), [0x05, 1, 4, 0, 0x02, 0x29]);
        let mut long = ask(&mut s, &[0x04, 11, 0, 12, 0]);
        assert_eq!(
            long.drain(..4).collect::<Vec<_>>(),
            [0x05, 2, 11, 0],
            "a 128-bit UUID, alone: the CCCD's is 16 bits"
        );
        assert_eq!(long, [0x11; 16]);
    }

    #[test]
    fn reads_and_writes_follow_the_properties() {
        let mut s = Server::new(&DB);
        assert_eq!(ask(&mut s, &[0x0a, 6, 0]), [0x0b, 1]);
        assert_eq!(ask(&mut s, &[0x0a, 3, 0]), [0x01, 0x0a, 3, 0, err::READ_NOT_PERMITTED]);
        assert_eq!(ask(&mut s, &[0x0a, 99, 0]), [0x01, 0x0a, 99, 0, err::INVALID_HANDLE]);
        assert_eq!(ask(&mut s, &[0x0a, 0, 0]), [0x01, 0x0a, 0, 0, err::INVALID_HANDLE]);
        assert_eq!(
            s.request(&[0x12, 8, 0, 2]),
            (Pdu::from_slice(&[0x13]), Some(ServerEvent::Written { handle: 8 }))
        );
        assert_eq!(s.value(8), Some(&[2u8][..]));
        assert_eq!(
            ask(&mut s, &[0x12, 8, 0, 2, 3]),
            [0x01, 0x12, 8, 0, err::INVALID_ATTRIBUTE_VALUE_LENGTH]
        );
        assert_eq!(
            ask(&mut s, &[0x12, 6, 0, 2]),
            [0x01, 0x12, 6, 0, err::WRITE_NOT_PERMITTED]
        );
        assert_eq!(
            ask(&mut s, &[0x12, 11, 0, 2]),
            [0x01, 0x12, 11, 0, err::WRITE_NOT_PERMITTED],
            "only without response"
        );
        assert_eq!(
            s.request(&[0x52, 11, 0, 7, 7]),
            (None, Some(ServerEvent::Written { handle: 11 }))
        );
        assert_eq!(
            s.request(&[0x52, 6, 0, 7]),
            (None, None),
            "a command that can't be done is dropped quietly"
        );
    }

    #[test]
    fn a_long_value_is_cut_to_the_mtu_and_read_on_by_blob() {
        let mut s = Server::new(&DB);
        let first = ask(&mut s, &[0x0a, 11, 0]);
        assert_eq!(first.len(), 23);
        assert_eq!(&first[1..], &b"Hermes, a long name to read"[..22]);
        assert_eq!(ask(&mut s, &[0x0c, 11, 0, 22, 0]), [&[0x0d][..], b" read"].concat());
        assert_eq!(
            ask(&mut s, &[0x0c, 11, 0, 28, 0]),
            [0x01, 0x0c, 11, 0, err::INVALID_OFFSET]
        );
        assert_eq!(ask(&mut s, &[0x08, 9, 0, 12, 0, 0x03, 0x28]).len(), 2 + 2 + 19);
        assert_eq!(ask(&mut s, &[0x02, 100, 0]), [0x03, att::MAX_MTU as u8, 0]);
        assert_eq!(s.mtu, 65);
        assert_eq!(
            ask(&mut s, &[0x0a, 11, 0]).len(),
            28,
            "the whole of it, now that it fits"
        );
    }

    #[test]
    fn a_cccd_takes_only_what_its_characteristic_does() {
        let mut s = Server::new(&DB);
        assert_eq!(
            s.request(&[0x12, 4, 0, 1, 0]).1,
            Some(ServerEvent::Subscribed {
                handle: 3,
                notify: true,
                indicate: false
            })
        );
        assert_eq!(s.subscribed(3), 1);
        assert_eq!(ask(&mut s, &[0x0a, 4, 0]), [0x0b, 1, 0]);
        assert_eq!(
            ask(&mut s, &[0x12, 4, 0, 2, 0]),
            [0x01, 0x12, 4, 0, err::CCCD_IMPROPERLY_CONFIGURED]
        );
        // And notifications of a characteristic that only indicates.
        assert_eq!(
            ask(&mut s, &[0x12, 12, 0, 1, 0]),
            [0x01, 0x12, 12, 0, err::CCCD_IMPROPERLY_CONFIGURED]
        );
        assert_eq!(
            ask(&mut s, &[0x12, 4, 0, 1]),
            [0x01, 0x12, 4, 0, err::INVALID_ATTRIBUTE_VALUE_LENGTH]
        );
        assert_eq!(
            s.request(&[0x12, 12, 0, 2, 0]).1,
            Some(ServerEvent::Subscribed {
                handle: 11,
                notify: false,
                indicate: true
            })
        );
        s.reset();
        assert_eq!(s.subscribed(3), 0);
    }

    #[test]
    fn malformed_and_unknown_requests() {
        let mut s = Server::new(&DB);
        assert_eq!(
            ask(&mut s, &[0x08, 5, 0, 1, 0, 0x03, 0x28]),
            [0x01, 0x08, 5, 0, err::INVALID_HANDLE],
            "start after end"
        );
        assert_eq!(
            ask(&mut s, &[0x08, 1, 0, 5, 0, 0x03]),
            [0x01, 0x08, 0, 0, err::INVALID_PDU]
        );
        assert_eq!(
            ask(&mut s, &[0x04, 0, 0, 5, 0]),
            [0x01, 0x04, 0, 0, err::INVALID_HANDLE],
            "handle 0"
        );
        assert_eq!(ask(&mut s, &[0x20, 1]), [0x01, 0x20, 0, 0, err::REQUEST_NOT_SUPPORTED]);
        assert_eq!(s.request(&[0x7f]), (None, None), "an unknown command is ignored");
        assert_eq!(
            ask(&mut s, &[0x04, 13, 0, 0xff, 0xff]),
            [0x01, 0x04, 13, 0, err::ATTRIBUTE_NOT_FOUND]
        );
    }
}
