//! The controller's side of HCI: commands taken apart and done by the link layer, and what it reports put into
//! events, and data both ways as ACL packets. Zephyr's `BT_CTLR`. What goes to the host waits in a queue of H4
//! packets, from which a transport, here only a function call, takes them.

use super::chsel::ChannelMap;
use super::hci::{self, event, le_event, opcode, pb, status};
use super::ll::{AdvParams, Config, ConnParams, LinkLayer, LlEvent, Role, ScanParams, error};
use super::pdu::{AdvType, Llid, MAX_DATA_PAYLOAD};
use super::{Address, Buf, Instant, Queue};

/// How many ACL packets the host may have here at once, which LE Read Buffer Size says.
pub const ACL_PACKETS: u8 = 4;

/// The events Vol 4 Part E 7.3.1 has on until a host says otherwise, and LE Meta's, bit 61, which it hasn't.
const DEFAULT_EVENT_MASK: u64 = 0x0000_1fff_ffff_ffff;
const DEFAULT_LE_EVENT_MASK: u64 = 0x1f;
const LE_META_BIT: u64 = 1 << 61;
const DISCONNECTION_COMPLETE_BIT: u64 = 1 << 4;
const ENCRYPTION_CHANGE_BIT: u64 = 1 << 7;
const KEY_REFRESH_COMPLETE_BIT: u64 = 1 << 47;

pub struct Controller {
    pub ll: LinkLayer,
    config: Config,
    out: Queue<(u8, hci::Packet), 12>,
    event_mask: u64,
    le_event_mask: u64,
}

impl Controller {
    pub fn new(config: Config) -> Self {
        Self {
            ll: LinkLayer::new(config),
            config,
            out: Queue::new(),
            event_mask: DEFAULT_EVENT_MASK,
            le_event_mask: DEFAULT_LE_EVENT_MASK,
        }
    }

    /// A packet from the host, by its H4 type. Commands are answered at once; what the link layer does about them
    /// comes later, by [`Controller::pump`].
    pub fn from_host(&mut self, kind: u8, packet: &[u8], now: Instant) {
        match kind {
            hci::COMMAND => {
                if let Some((op, params)) = hci::parse_command(packet) {
                    self.command(op, params, now);
                }
            }
            hci::ACL => {
                // Data for no connection, or bigger than the buffers said, is the host's error, and dropped.
                if let Some((handle, flag, data)) = hci::parse_acl(packet)
                    && data.len() <= MAX_DATA_PAYLOAD
                {
                    let llid = if flag == pb::CONTINUING {
                        Llid::Continuation
                    } else {
                        Llid::Start
                    };
                    let _ = self.ll.send(handle, llid, data);
                }
            }
            _ => {}
        }
    }

    /// What's next for the host: its H4 type and the packet.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn to_host(&mut self) -> Option<(u8, hci::Packet)> {
        self.pump();
        self.out.pop()
    }

    /// Whether there's anything for the host, now or once the link layer's reports are turned into packets.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn has_output(&mut self) -> bool {
        self.pump();
        !self.out.is_empty()
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn emit(&mut self, kind: u8, packet: hci::Packet) {
        // Room's made for answers to commands before they're done, so this only loses advertising reports.
        let _ = self.out.push((kind, packet));
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn complete(&mut self, op: u16, params: &[u8]) {
        let mut p = Buf::<255>::new();
        p.push(1);
        p.push_u16(op);
        p.extend(params);
        self.emit(hci::EVENT, hci::event(event::COMMAND_COMPLETE, p.as_slice()));
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn command_status(&mut self, op: u16, result: u8) {
        let mut p = Buf::<4>::new();
        p.push(result);
        p.push(1);
        p.push_u16(op);
        self.emit(hci::EVENT, hci::event(event::COMMAND_STATUS, p.as_slice()));
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn le_meta(&mut self, subevent: u8, params: &[u8]) {
        if self.event_mask & LE_META_BIT == 0 || self.le_event_mask & (1 << (subevent - 1)) == 0 {
            return;
        }
        let mut p = Buf::<255>::new();
        p.push(subevent);
        p.extend(params);
        self.emit(hci::EVENT, hci::event(event::LE_META, p.as_slice()));
    }

    fn command(&mut self, op: u16, p: &[u8], now: Instant) {
        let u16_at = |i: usize| p.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let address_at = |i: usize, random: bool| {
            let mut b = [0; 6];
            if let Some(s) = p.get(i..i + 6) {
                b.copy_from_slice(s);
            }
            Address::new(b, random)
        };
        let result = |r: Result<(), u8>| r.err().unwrap_or(status::SUCCESS);
        match op {
            opcode::RESET => {
                self.ll = LinkLayer::new(self.config);
                self.event_mask = DEFAULT_EVENT_MASK;
                self.le_event_mask = DEFAULT_LE_EVENT_MASK;
                self.out.clear();
                self.complete(op, &[status::SUCCESS]);
            }
            opcode::SET_EVENT_MASK | opcode::LE_SET_EVENT_MASK if p.len() == 8 => {
                let mut b = [0; 8];
                b.copy_from_slice(p);
                if op == opcode::SET_EVENT_MASK {
                    self.event_mask = u64::from_le_bytes(b);
                } else {
                    self.le_event_mask = u64::from_le_bytes(b);
                }
                self.complete(op, &[status::SUCCESS]);
            }
            opcode::READ_LOCAL_VERSION => {
                // HCI and LMP 0x09, Bluetooth 5.0; no company's.
                self.complete(op, &[status::SUCCESS, 0x09, 0, 0, 0x09, 0xff, 0xff, 0, 0]);
            }
            opcode::READ_LOCAL_FEATURES => {
                // LE supported, and BR/EDR not: bits 38 and 37.
                self.complete(op, &[status::SUCCESS, 0, 0, 0, 0, 0x60, 0, 0, 0]);
            }
            opcode::READ_BD_ADDR => {
                // No public address: the host gives a random static one by LE Set Random Address.
                self.complete(op, &[status::SUCCESS, 0, 0, 0, 0, 0, 0]);
            }
            opcode::LE_READ_BUFFER_SIZE => {
                self.complete(op, &[status::SUCCESS, MAX_DATA_PAYLOAD as u8, 0, ACL_PACKETS]);
            }
            opcode::LE_READ_LOCAL_FEATURES => {
                let mut b = [0; 9];
                b[1..].copy_from_slice(&self.ll.features().to_le_bytes());
                self.complete(op, &b);
            }
            opcode::LE_SET_RANDOM_ADDRESS if p.len() == 6 => {
                let r = self.ll.set_address(address_at(0, true));
                self.complete(op, &[result(r)]);
            }
            opcode::LE_SET_ADV_PARAMS if p.len() == 15 => {
                let kind = match p[4] {
                    0x00 => Some(AdvType::AdvInd),
                    0x02 => Some(AdvType::AdvScanInd),
                    0x03 => Some(AdvType::AdvNonconnInd),
                    // Directed advertising, which this hasn't got.
                    _ => None,
                };
                let r = match kind {
                    Some(kind) => self.ll.set_adv_params(AdvParams {
                        interval_us: u32::from(u16_at(0)) * 625,
                        kind,
                        channels: p[13],
                    }),
                    None => Err(error::UNSUPPORTED_FEATURE),
                };
                self.complete(op, &[result(r)]);
            }
            opcode::LE_READ_ADV_TX_POWER => self.complete(op, &[status::SUCCESS, 0]),
            opcode::LE_SET_ADV_DATA | opcode::LE_SET_SCAN_RSP_DATA if p.len() == 32 => {
                let data = &p[1..1 + usize::from(p[0]).min(31)];
                let r = if op == opcode::LE_SET_ADV_DATA {
                    self.ll.set_adv_data(data)
                } else {
                    self.ll.set_scan_rsp_data(data)
                };
                self.complete(op, &[result(r)]);
            }
            opcode::LE_SET_ADV_ENABLE if p.len() == 1 => {
                let r = self.ll.set_advertising(p[0] != 0, now);
                self.complete(op, &[result(r)]);
            }
            opcode::LE_SET_SCAN_PARAMS if p.len() == 7 => {
                let params = ScanParams {
                    active: p[0] == 1,
                    interval_us: u32::from(u16_at(1)) * 625,
                    window_us: u32::from(u16_at(3)) * 625,
                };
                let r = self.ll.set_scan_params(params);
                self.complete(op, &[result(r)]);
            }
            opcode::LE_SET_SCAN_ENABLE if p.len() == 2 => {
                let r = self.ll.set_scanning(p[0] != 0, p[1] != 0, now);
                self.complete(op, &[result(r)]);
            }
            opcode::LE_CREATE_CONNECTION if p.len() == 25 => {
                let scan = ScanParams {
                    active: false,
                    interval_us: u32::from(u16_at(0)) * 625,
                    window_us: u32::from(u16_at(2)) * 625,
                };
                let params = ConnParams {
                    interval: u16_at(13),
                    latency: u16_at(17),
                    timeout: u16_at(19),
                };
                // The filter accept list, policy 1, this hasn't got.
                let r = if p[4] != 0 {
                    Err(error::UNSUPPORTED_FEATURE)
                } else {
                    self.ll
                        .create_connection(address_at(6, p[5] & 1 != 0), scan, params, now)
                };
                self.command_status(op, result(r));
            }
            opcode::LE_CREATE_CONNECTION_CANCEL => {
                let r = self.ll.cancel_connection();
                self.complete(op, &[result(r)]);
            }
            opcode::DISCONNECT if p.len() == 3 => {
                let r = self.ll.disconnect(u16_at(0), p[2]);
                self.command_status(op, result(r));
            }
            opcode::LE_CONNECTION_UPDATE if p.len() == 14 => {
                let params = ConnParams {
                    interval: u16_at(2),
                    latency: u16_at(6),
                    timeout: u16_at(8),
                };
                let r = match self.ll.connection(u16_at(0)) {
                    None => Err(error::UNKNOWN_CONNECTION),
                    // A slave would need the Connection Parameters Request procedure, which this hasn't got: its host
                    // asks by L2CAP instead.
                    Some(c) if c.role == Role::Slave => Err(error::UNSUPPORTED_REMOTE_FEATURE),
                    _ => self.ll.update_connection(u16_at(0), params),
                };
                self.command_status(op, result(r));
            }
            opcode::LE_START_ENCRYPTION if p.len() == 28 => {
                let mut rand = [0; 8];
                rand.copy_from_slice(&p[2..10]);
                let r = self
                    .ll
                    .start_encryption(u16_at(0), rand, u16_at(10), reversed(&p[12..28]));
                self.command_status(op, result(r));
            }
            opcode::LE_LTK_REQUEST_REPLY | opcode::LE_LTK_REQUEST_NEGATIVE_REPLY
                if p.len() == if op == opcode::LE_LTK_REQUEST_REPLY { 18 } else { 2 } =>
            {
                let ltk = (op == opcode::LE_LTK_REQUEST_REPLY).then(|| reversed(&p[2..18]));
                let r = self.ll.ltk_reply(u16_at(0), ltk);
                self.complete(op, &[result(r), p[0], p[1]]);
            }
            opcode::LE_SET_HOST_CHANNEL_CLASSIFICATION if p.len() == 5 => {
                let mut map = [0; 5];
                map.copy_from_slice(p);
                let r = self.ll.set_host_channel_map(ChannelMap(map));
                self.complete(op, &[result(r)]);
            }
            opcode::LE_READ_CHANNEL_MAP if p.len() == 2 => match self.ll.connection(u16_at(0)) {
                Some(c) => {
                    let mut b = [0; 8];
                    b[1..3].copy_from_slice(&p[..2]);
                    b[3..].copy_from_slice(&c.channel_map.0);
                    self.complete(op, &b);
                }
                _ => self.complete(op, &[error::UNKNOWN_CONNECTION, p[0], p[1], 0, 0, 0, 0, 0]),
            },
            // A known command with the wrong length.
            opcode::SET_EVENT_MASK
            | opcode::LE_SET_EVENT_MASK
            | opcode::LE_SET_RANDOM_ADDRESS
            | opcode::LE_SET_ADV_PARAMS
            | opcode::LE_SET_ADV_DATA
            | opcode::LE_SET_SCAN_RSP_DATA
            | opcode::LE_SET_ADV_ENABLE
            | opcode::LE_SET_SCAN_PARAMS
            | opcode::LE_SET_SCAN_ENABLE
            | opcode::LE_SET_HOST_CHANNEL_CLASSIFICATION
            | opcode::LE_LTK_REQUEST_REPLY
            | opcode::LE_LTK_REQUEST_NEGATIVE_REPLY => self.complete(op, &[error::INVALID_PARAMETERS]),
            opcode::LE_CREATE_CONNECTION
            | opcode::DISCONNECT
            | opcode::LE_CONNECTION_UPDATE
            | opcode::LE_START_ENCRYPTION => self.command_status(op, error::INVALID_PARAMETERS),
            _ => self.complete(op, &[status::UNKNOWN_COMMAND]),
        }
    }

    /// Turns what the link layer's reported into events, and data it's had into ACL packets, while there's room.
    pub fn pump(&mut self) {
        while self.out.len() + 2 < 12 {
            if let Some(e) = self.ll.take_event() {
                self.ll_event(e);
                continue;
            }
            match self.ll.take_rx() {
                Some(pdu) => {
                    let flag = if pdu.llid == Llid::Start as u8 {
                        pb::FIRST_FLUSHABLE
                    } else {
                        pb::CONTINUING
                    };
                    self.emit(hci::ACL, hci::acl(pdu.handle, flag, pdu.payload()));
                }
                None => break,
            }
        }
    }

    fn ll_event(&mut self, e: LlEvent) {
        match e {
            LlEvent::AdvReport {
                kind,
                address,
                rssi,
                data,
            } => {
                let mut p = Buf::<255>::new();
                p.push(1);
                p.push(kind);
                p.push(address.kind());
                p.extend(&address.bytes);
                p.push(data.len as u8);
                p.extend(data.as_slice());
                p.push(rssi as u8);
                self.le_meta(le_event::ADVERTISING_REPORT, p.as_slice());
            }
            LlEvent::Connected {
                handle,
                role,
                peer,
                params,
                csa2,
                master_sca,
            } => {
                let mut p = Buf::<32>::new();
                p.push(status::SUCCESS);
                p.push_u16(handle);
                p.push(if role == Role::Master { 0 } else { 1 });
                p.push(peer.kind());
                p.extend(&peer.bytes);
                p.push_u16(params.interval);
                p.push_u16(params.latency);
                p.push_u16(params.timeout);
                // HCI's clock accuracy runs the other way from the link layer's SCA: 0 is 500 ppm, 7 is 20.
                p.push(master_sca.min(7));
                self.le_meta(le_event::CONNECTION_COMPLETE, p.as_slice());
                let mut c = Buf::<3>::new();
                c.push_u16(handle);
                c.push(csa2 as u8);
                self.le_meta(le_event::CHANNEL_SELECTION_ALGORITHM, c.as_slice());
            }
            LlEvent::ConnectCancelled => {
                let mut p = [0u8; 18];
                p[0] = error::UNKNOWN_CONNECTION;
                self.le_meta(le_event::CONNECTION_COMPLETE, &p);
            }
            LlEvent::Disconnected { handle, reason } => {
                let handle = handle.to_le_bytes();
                if self.event_mask & DISCONNECTION_COMPLETE_BIT != 0 {
                    let p = [status::SUCCESS, handle[0], handle[1], reason];
                    self.emit(hci::EVENT, hci::event(event::DISCONNECTION_COMPLETE, &p));
                }
            }
            LlEvent::ConnUpdated { handle, params } => {
                let mut p = Buf::<9>::new();
                p.push(status::SUCCESS);
                p.push_u16(handle);
                p.push_u16(params.interval);
                p.push_u16(params.latency);
                p.push_u16(params.timeout);
                self.le_meta(le_event::CONNECTION_UPDATE_COMPLETE, p.as_slice());
            }
            LlEvent::LtkRequest { handle, rand, ediv } => {
                let mut p = Buf::<12>::new();
                p.push_u16(handle);
                p.extend(&rand);
                p.push_u16(ediv);
                self.le_meta(le_event::LTK_REQUEST, p.as_slice());
            }
            LlEvent::EncryptionChanged {
                handle,
                status,
                enabled,
                refreshed,
            } => {
                let handle = handle.to_le_bytes();
                if refreshed {
                    if self.event_mask & KEY_REFRESH_COMPLETE_BIT != 0 {
                        let p = [status, handle[0], handle[1]];
                        self.emit(hci::EVENT, hci::event(event::KEY_REFRESH_COMPLETE, &p));
                    }
                } else if self.event_mask & ENCRYPTION_CHANGE_BIT != 0 {
                    let p = [status, handle[0], handle[1], enabled as u8];
                    self.emit(hci::EVENT, hci::event(event::ENCRYPTION_CHANGE, &p));
                }
            }
            LlEvent::Completed { handle, count } => {
                let handle = handle.to_le_bytes();
                // Not maskable, Vol 4 Part E 7.7.19.
                let p = [1, handle[0], handle[1], count, 0];
                self.emit(hci::EVENT, hci::event(event::NUMBER_OF_COMPLETED_PACKETS, &p));
            }
        }
    }
}

/// A key as HCI carries it, least significant byte first, as AES takes it, most significant first; or the other way.
fn reversed(b: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (o, x) in out.iter_mut().zip(b.iter().rev()) {
        *o = *x;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controller() -> Controller {
        Controller::new(Config {
            address: Address::new([1, 2, 3, 4, 5, 0xc6], true),
            seed: 1,
            csa2: true,
            aes: None,
            max_conn: 1,
        })
    }

    fn command(c: &mut Controller, op: u16, params: &[u8]) -> (u8, std::vec::Vec<u8>) {
        c.from_host(hci::COMMAND, hci::command(op, params).as_slice(), Instant(0));
        let (kind, packet) = c.to_host().expect("an answer");
        assert_eq!(kind, hci::EVENT);
        let (code, p) = hci::parse_event(packet.as_slice()).unwrap();
        (code, p.to_vec())
    }

    #[test]
    fn commands_are_answered_as_the_specification_says() {
        let mut c = controller();
        assert_eq!(
            command(&mut c, opcode::RESET, &[]),
            (event::COMMAND_COMPLETE, std::vec![1, 0x03, 0x0c, 0])
        );
        let (_, p) = command(&mut c, opcode::LE_READ_BUFFER_SIZE, &[]);
        assert_eq!(p, [1, 0x02, 0x20, 0, 27, 0, ACL_PACKETS]);
        let (_, p) = command(&mut c, 0x0c14, &[]);
        assert_eq!(
            p,
            [1, 0x14, 0x0c, status::UNKNOWN_COMMAND],
            "Read Local Name, which isn't here"
        );
        let (_, p) = command(&mut c, opcode::LE_SET_ADV_ENABLE, &[]);
        assert_eq!(p[3], error::INVALID_PARAMETERS, "no parameter");
        let (code, p) = command(&mut c, opcode::DISCONNECT, &[1, 0, 0x13]);
        assert_eq!(
            (code, p),
            (
                event::COMMAND_STATUS,
                std::vec![error::UNKNOWN_CONNECTION, 1, 0x06, 0x04]
            )
        );
    }

    #[test]
    fn le_meta_events_wait_for_the_host_to_ask_for_them() {
        let mut c = controller();
        c.ll_event(LlEvent::ConnUpdated {
            handle: 1,
            params: ConnParams {
                interval: 6,
                latency: 0,
                timeout: 10,
            },
        });
        assert!(c.to_host().is_none(), "bit 61 is off until Set Event Mask");
        command(&mut c, opcode::SET_EVENT_MASK, &u64::MAX.to_le_bytes());
        c.ll_event(LlEvent::ConnUpdated {
            handle: 1,
            params: ConnParams {
                interval: 6,
                latency: 0,
                timeout: 10,
            },
        });
        let (_, packet) = c.to_host().unwrap();
        assert_eq!(
            packet.as_slice()[..3],
            [event::LE_META, 10, le_event::CONNECTION_UPDATE_COMPLETE]
        );
    }
}
