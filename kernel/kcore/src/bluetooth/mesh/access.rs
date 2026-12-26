//! The access layer, Mesh Protocol 3.7, and the models here: the Configuration Server and Client (4.4), the Health
//! Server (4.4.3 of the Protocol, 4.2 of the Model specification for its messages), and the Generic OnOff Server
//! and Client (Mesh Model 3.1.1). One element, the primary; SIG models only, no vendor opcodes.
//!
//! A message reaches a model only under a key the model may use, 3.7.4.4: the device key for configuration, and an
//! application key bound to the model for the rest; and only at an address it has, its element's, a group it's
//! subscribed to, or all nodes.

use super::{ALL_NODES, Ctx, Event, Mesh, Publish, SendKey, is_unicast};
use crate::bluetooth::Buf;

/// SIG model identifiers.
pub mod model {
    pub const CFG_SRV: u16 = 0x0000;
    pub const CFG_CLI: u16 = 0x0001;
    pub const HEALTH_SRV: u16 = 0x0002;
    pub const ONOFF_SRV: u16 = 0x1000;
    pub const ONOFF_CLI: u16 = 0x1001;
}

/// Opcodes: one byte's in the low byte, two bytes' as they're sent, first byte high.
pub mod op {
    pub const APP_KEY_ADD: u16 = 0x00;
    pub const APP_KEY_STATUS: u16 = 0x8003;
    pub const COMP_DATA_GET: u16 = 0x8008;
    pub const COMP_DATA_STATUS: u16 = 0x02;
    pub const BEACON_GET: u16 = 0x8009;
    pub const BEACON_SET: u16 = 0x800a;
    pub const BEACON_STATUS: u16 = 0x800b;
    pub const DEFAULT_TTL_GET: u16 = 0x800c;
    pub const DEFAULT_TTL_SET: u16 = 0x800d;
    pub const DEFAULT_TTL_STATUS: u16 = 0x800e;
    pub const RELAY_GET: u16 = 0x8026;
    pub const RELAY_SET: u16 = 0x8027;
    pub const RELAY_STATUS: u16 = 0x8028;
    pub const MOD_APP_BIND: u16 = 0x803d;
    pub const MOD_APP_STATUS: u16 = 0x803e;
    pub const MOD_PUB_SET: u16 = 0x03;
    pub const MOD_PUB_STATUS: u16 = 0x8019;
    pub const MOD_SUB_ADD: u16 = 0x801b;
    pub const MOD_SUB_STATUS: u16 = 0x801f;
    pub const NODE_RESET: u16 = 0x8049;
    pub const NODE_RESET_STATUS: u16 = 0x804a;

    pub const HEALTH_CURRENT_STATUS: u16 = 0x04;
    pub const HEALTH_FAULT_STATUS: u16 = 0x05;
    pub const HEALTH_FAULT_CLEAR: u16 = 0x802f;
    pub const HEALTH_FAULT_CLEAR_UNACK: u16 = 0x8030;
    pub const HEALTH_FAULT_GET: u16 = 0x8031;
    pub const HEALTH_FAULT_TEST: u16 = 0x8032;
    pub const HEALTH_FAULT_TEST_UNACK: u16 = 0x8033;
    pub const HEALTH_PERIOD_GET: u16 = 0x8034;
    pub const HEALTH_PERIOD_SET: u16 = 0x8035;
    pub const HEALTH_PERIOD_SET_UNACK: u16 = 0x8036;
    pub const HEALTH_PERIOD_STATUS: u16 = 0x8037;
    pub const ATTENTION_GET: u16 = 0x8004;
    pub const ATTENTION_SET: u16 = 0x8005;
    pub const ATTENTION_SET_UNACK: u16 = 0x8006;
    pub const ATTENTION_STATUS: u16 = 0x8007;

    pub const ONOFF_GET: u16 = 0x8201;
    pub const ONOFF_SET: u16 = 0x8202;
    pub const ONOFF_SET_UNACK: u16 = 0x8203;
    pub const ONOFF_STATUS: u16 = 0x8204;
}

/// The Configuration Server's status codes, 4.3.5.
pub mod status {
    pub const SUCCESS: u8 = 0x00;
    pub const INVALID_ADDRESS: u8 = 0x01;
    pub const INVALID_MODEL: u8 = 0x02;
    pub const INVALID_APPKEY_INDEX: u8 = 0x03;
    pub const INVALID_NETKEY_INDEX: u8 = 0x04;
    pub const INSUFFICIENT_RESOURCES: u8 = 0x05;
    pub const KEY_INDEX_ALREADY_STORED: u8 = 0x06;
    pub const INVALID_PUBLICATION_PARAMETERS: u8 = 0x07;
    pub const FEATURE_NOT_SUPPORTED: u8 = 0x0a;
    pub const CANNOT_BIND: u8 = 0x0d;
    pub const UNSPECIFIED: u8 = 0x10;
}

/// An access message's opcode and parameters, 3.7.3.1. Vendor opcodes, three bytes, and 0x7f, RFU, aren't taken.
pub fn parse_opcode(p: &[u8]) -> Option<(u16, &[u8])> {
    let b0 = *p.first()?;
    match b0 >> 6 {
        0 | 1 if b0 != 0x7f => Some((u16::from(b0), &p[1..])),
        2 if p.len() >= 2 => Some((u16::from_be_bytes([b0, p[1]]), &p[2..])),
        _ => None,
    }
}

pub type Message = Buf<{ super::transport::MAX_ACCESS }>;

/// An access message: its opcode, then its parameters.
pub fn message(opcode: u16, params: &[u8]) -> Message {
    let mut m = Message::new();
    if opcode < 0x7f {
        m.push(opcode as u8);
    } else {
        m.extend(&opcode.to_be_bytes());
    }
    m.extend(params);
    m
}

fn le16(p: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([p[at], p[at + 1]])
}

/// Two 12-bit key indexes in three bytes, 4.3.1.1.
pub fn pack_indexes(a: u16, b: u16) -> [u8; 3] {
    let v = u32::from(a & 0xfff) | u32::from(b & 0xfff) << 12;
    let le = v.to_le_bytes();
    [le[0], le[1], le[2]]
}

pub fn unpack_indexes(p: &[u8]) -> (u16, u16) {
    let v = u32::from_le_bytes([p[0], p[1], p[2], 0]);
    ((v & 0xfff) as u16, (v >> 12) as u16)
}

/// Which model an opcode's for.
fn model_of(opcode: u16) -> Option<u16> {
    use op::*;
    Some(match opcode {
        APP_KEY_ADD | COMP_DATA_GET | BEACON_GET | BEACON_SET | DEFAULT_TTL_GET | DEFAULT_TTL_SET | RELAY_GET
        | RELAY_SET | MOD_APP_BIND | MOD_PUB_SET | MOD_SUB_ADD | NODE_RESET => model::CFG_SRV,
        APP_KEY_STATUS | COMP_DATA_STATUS | BEACON_STATUS | DEFAULT_TTL_STATUS | RELAY_STATUS | MOD_APP_STATUS
        | MOD_PUB_STATUS | MOD_SUB_STATUS | NODE_RESET_STATUS => model::CFG_CLI,
        HEALTH_FAULT_CLEAR
        | HEALTH_FAULT_CLEAR_UNACK
        | HEALTH_FAULT_GET
        | HEALTH_FAULT_TEST
        | HEALTH_FAULT_TEST_UNACK
        | HEALTH_PERIOD_GET
        | HEALTH_PERIOD_SET
        | HEALTH_PERIOD_SET_UNACK
        | ATTENTION_GET
        | ATTENTION_SET
        | ATTENTION_SET_UNACK => model::HEALTH_SRV,
        ONOFF_GET | ONOFF_SET | ONOFF_SET_UNACK => model::ONOFF_SRV,
        ONOFF_STATUS => model::ONOFF_CLI,
        _ => return None,
    })
}

impl Mesh {
    /// Whether `ctx`'s key is one `model` may be reached by: the device key for configuration's, and an application
    /// key bound to it for the rest; and its destination one the model has.
    fn may_reach(&self, model_id: u16, ctx: &Ctx) -> bool {
        let Some(m) = self.model(model_id) else {
            return false;
        };
        let key_ok = match (model_id, ctx.key) {
            (model::CFG_SRV, SendKey::Device) => true,
            (model::CFG_CLI, SendKey::NodeDevice(a)) => a == ctx.src,
            (model::CFG_SRV | model::CFG_CLI, _) => false,
            (_, SendKey::App(index)) => m.keys.contains(&Some(index)),
            _ => false,
        };
        let dst_ok = ctx.dst == self.address
            || (!matches!(model_id, model::CFG_SRV | model::CFG_CLI)
                && (ctx.dst == ALL_NODES || m.groups.contains(&ctx.dst)));
        key_ok && dst_ok
    }

    pub(crate) fn access_received(&mut self, ctx: &Ctx, payload: &[u8]) {
        let Some((opcode, params)) = parse_opcode(payload) else {
            return;
        };
        let Some(model_id) = model_of(opcode) else {
            return;
        };
        if !self.may_reach(model_id, ctx) {
            return;
        }
        match model_id {
            model::CFG_SRV => self.config_server(ctx, opcode, params),
            model::CFG_CLI => self.config_client(ctx, opcode, params),
            model::HEALTH_SRV => self.health_server(ctx, opcode, params),
            model::ONOFF_SRV => self.onoff_server(ctx, opcode, params),
            _ => self.onoff_client(ctx, opcode, params),
        }
    }

    /// Answers the message `ctx` describes, under the same key.
    fn reply(&mut self, ctx: &Ctx, opcode: u16, params: &[u8]) {
        let m = message(opcode, params);
        self.send_access(ctx.src, ctx.key, None, m.as_slice());
    }

    /// Composition Data page 0, 4.2.2.1: company, product, version, CRPL and features, then element 0's location
    /// and its SIG models.
    pub fn composition_data(&self) -> Buf<48> {
        let mut b = Buf::new();
        b.push_u16(self.config.cid);
        b.push_u16(self.config.pid);
        b.push_u16(self.config.vid);
        b.push_u16(super::CRPL as u16);
        b.push_u16(u16::from(self.config.relay));
        b.push_u16(0);
        b.push(self.config.models.len() as u8);
        b.push(0);
        for &m in self.config.models {
            b.push_u16(m);
        }
        b
    }

    fn config_server(&mut self, ctx: &Ctx, opcode: u16, p: &[u8]) {
        match opcode {
            op::APP_KEY_ADD if p.len() == 19 => {
                let (net, app) = unpack_indexes(p);
                let mut key = [0u8; 16];
                key.copy_from_slice(&p[3..]);
                let status = self.app_key_add(net, app, key);
                let mut r = [status, 0, 0, 0];
                r[1..].copy_from_slice(&p[..3]);
                self.reply(ctx, op::APP_KEY_STATUS, &r);
            }
            op::COMP_DATA_GET if p.len() == 1 => {
                // Page 0, the only one: what's asked for past it is answered with the highest there is.
                let mut r = Buf::<49>::new();
                r.push(0);
                r.extend(self.composition_data().as_slice());
                self.reply(ctx, op::COMP_DATA_STATUS, r.as_slice());
            }
            op::BEACON_GET if p.is_empty() => self.reply(ctx, op::BEACON_STATUS, &[u8::from(self.beacon)]),
            op::BEACON_SET if p.len() == 1 && p[0] <= 1 => {
                self.beacon = p[0] == 1;
                self.reply(ctx, op::BEACON_STATUS, &[p[0]]);
            }
            op::DEFAULT_TTL_GET if p.is_empty() => self.reply(ctx, op::DEFAULT_TTL_STATUS, &[self.default_ttl]),
            // 1 and above 0x7f are prohibited, 4.2.7: no answer.
            op::DEFAULT_TTL_SET if p.len() == 1 && p[0] != 1 && p[0] <= 0x7f => {
                self.default_ttl = p[0];
                self.reply(ctx, op::DEFAULT_TTL_STATUS, &[p[0]]);
            }
            op::RELAY_GET if p.is_empty() => self.relay_status(ctx),
            op::RELAY_SET if p.len() == 2 && p[0] <= 1 => {
                self.set_relay(p[0] == 1);
                self.relay_status(ctx);
            }
            op::MOD_APP_BIND if p.len() == 6 || p.len() == 8 => {
                let elem = le16(p, 0);
                let index = le16(p, 2) & 0xfff;
                let status = if elem != self.address {
                    status::INVALID_ADDRESS
                } else if p.len() == 8 {
                    status::INVALID_MODEL
                } else {
                    self.bind(le16(p, 4), index)
                };
                let mut r = [0u8; 9];
                r[0] = status;
                r[1..1 + p.len()].copy_from_slice(p);
                self.reply(ctx, op::MOD_APP_STATUS, &r[..1 + p.len()]);
            }
            op::MOD_SUB_ADD if p.len() == 6 => {
                let status = if le16(p, 0) != self.address {
                    status::INVALID_ADDRESS
                } else {
                    self.subscribe(le16(p, 4), le16(p, 2))
                };
                let mut r = [0u8; 7];
                r[0] = status;
                r[1..].copy_from_slice(p);
                self.reply(ctx, op::MOD_SUB_STATUS, &r);
            }
            op::MOD_PUB_SET => {
                if let Some(status) = self.publication_set(p) {
                    self.reply(ctx, op::MOD_PUB_STATUS, status.as_slice());
                }
            }
            op::NODE_RESET if p.is_empty() => {
                self.reply(ctx, op::NODE_RESET_STATUS, &[]);
                self.reset();
                self.event(Event::Reset);
            }
            _ => {}
        }
    }

    /// Does what a Publication Set says, and gives its status's parameters, or nothing where a message isn't to be
    /// answered. As Zephyr has it: the address, key, TTL, period and retransmission in a status are what's set now,
    /// which is all zeros once there's no publishing, and zeros too where it couldn't be done.
    pub(crate) fn publication_set(&mut self, p: &[u8]) -> Option<Buf<14>> {
        // With a SIG model's identifier, or with a vendor one's.
        if p.len() != 11 && p.len() != 13 {
            return None;
        }
        // A TTL is up to 0x7f, or 0xff for the node's own.
        if !is_unicast(le16(p, 0)) || (0x80..=0xfe).contains(&p[6]) {
            return None;
        }
        let result = self.publish_as(p);
        let mut status = Buf::new();
        status.push(result.err().unwrap_or(status::SUCCESS));
        status.extend(&p[..2]);
        let now = result.unwrap_or_default().unwrap_or_default();
        status.push_u16(now.address);
        status.push_u16(now.app_index);
        // No period, which is why there's none in what's kept.
        status.extend(&[now.ttl, 0, now.retransmit]);
        status.extend(&p[9..]);
        Some(status)
    }

    /// What a model publishes from now on, or the status code of why it can't.
    fn publish_as(&mut self, p: &[u8]) -> Result<Option<Publish>, u8> {
        let (address, key) = (le16(p, 2), le16(p, 4));
        let index = key & 0xfff;
        if le16(p, 0) != self.address {
            return Err(status::INVALID_ADDRESS);
        }
        let known = self.app_key(index).is_some();
        let model_id = le16(p, 9);
        let m = match p.len() {
            11 => self.model_mut(model_id),
            _ => None,
        }
        .ok_or(status::INVALID_MODEL)?;
        // Configuration's models publish nothing.
        if matches!(model_id, model::CFG_SRV | model::CFG_CLI) {
            return Err(status::INVALID_PUBLICATION_PARAMETERS);
        }
        // Under a friend's credentials, 4.2.2.4.
        if key & 0x1000 != 0 {
            return Err(status::FEATURE_NOT_SUPPORTED);
        }
        // Every so often: no model here has anything to say but when it changes.
        if p[7] != 0 {
            return Err(status::INVALID_PUBLICATION_PARAMETERS);
        }
        // To the unassigned address is publishing no more, 4.2.2.1, whatever key is said.
        if address != super::UNASSIGNED && !(known && m.keys.contains(&Some(index))) {
            return Err(status::INVALID_APPKEY_INDEX);
        }
        m.publish = (address != super::UNASSIGNED).then_some(Publish {
            address,
            app_index: index,
            ttl: p[6],
            retransmit: p[8],
        });
        Ok(m.publish)
    }

    fn relay_status(&mut self, ctx: &Ctx) {
        let state = if !self.config.relay { 2 } else { u8::from(self.relay) };
        // Relay retransmit: RELAY_TRANSMITS - 1 times, every 20 ms, as 10 ms steps less one.
        let retransmit = (super::RELAY_TRANSMITS - 1) | ((super::ADV_INTERVAL_MS / 10 - 1) as u8) << 3;
        self.reply(ctx, op::RELAY_STATUS, &[state, retransmit]);
    }

    fn config_client(&mut self, ctx: &Ctx, opcode: u16, p: &[u8]) {
        let status = match opcode {
            op::COMP_DATA_STATUS if !p.is_empty() => {
                self.composition = Buf::from_slice(&p[1..p.len().min(65)]).map(|b| (ctx.src, b));
                status::SUCCESS
            }
            op::NODE_RESET_STATUS => status::SUCCESS,
            _ if !p.is_empty() => p[0],
            _ => return,
        };
        self.event(Event::ConfigStatus {
            src: ctx.src,
            opcode,
            status,
        });
    }

    fn health_server(&mut self, ctx: &Ctx, opcode: u16, p: &[u8]) {
        match opcode {
            // No faults, ever: test 0, this company, an empty array.
            op::HEALTH_FAULT_GET | op::HEALTH_FAULT_CLEAR if p.len() == 2 => {
                self.reply(ctx, op::HEALTH_FAULT_STATUS, &[0, p[0], p[1]]);
            }
            op::HEALTH_FAULT_TEST if p.len() == 3 => self.reply(ctx, op::HEALTH_FAULT_STATUS, &[p[0], p[1], p[2]]),
            op::HEALTH_FAULT_CLEAR_UNACK | op::HEALTH_FAULT_TEST_UNACK => {}
            op::HEALTH_PERIOD_GET if p.is_empty() => self.reply(ctx, op::HEALTH_PERIOD_STATUS, &[self.health_period]),
            op::HEALTH_PERIOD_SET | op::HEALTH_PERIOD_SET_UNACK if p.len() == 1 && p[0] <= 15 => {
                self.health_period = p[0];
                if opcode == op::HEALTH_PERIOD_SET {
                    self.reply(ctx, op::HEALTH_PERIOD_STATUS, &[p[0]]);
                }
            }
            op::ATTENTION_GET if p.is_empty() => self.reply(ctx, op::ATTENTION_STATUS, &[self.attention]),
            op::ATTENTION_SET | op::ATTENTION_SET_UNACK if p.len() == 1 => {
                self.attention = p[0];
                self.event(Event::Attention { seconds: p[0] });
                if opcode == op::ATTENTION_SET {
                    self.reply(ctx, op::ATTENTION_STATUS, &[p[0]]);
                }
            }
            _ => {}
        }
    }

    fn onoff_server(&mut self, ctx: &Ctx, opcode: u16, p: &[u8]) {
        match opcode {
            op::ONOFF_GET if p.is_empty() => self.reply(ctx, op::ONOFF_STATUS, &[u8::from(self.onoff)]),
            // OnOff, TID, and a transition time and delay or neither; OnOff above 1 is prohibited, Model 3.1.1.
            op::ONOFF_SET | op::ONOFF_SET_UNACK if (p.len() == 2 || p.len() == 4) && p[0] <= 1 => {
                let now = self.now_ms;
                let tid = p[1];
                // The same TID from the same source to the same destination within 6 s is the same message again,
                // Model 3.3.1.2.2: answered, but not done twice.
                let again = self.onoff_last.is_some_and(|(src, dst, t, at)| {
                    src == ctx.src && dst == ctx.dst && t == tid && now.wrapping_sub(at) < super::TID_WINDOW_MS
                });
                self.onoff_last = Some((ctx.src, ctx.dst, tid, now));
                if !again {
                    let on = p[0] == 1;
                    let changed = on != self.onoff;
                    self.onoff = on;
                    self.event(Event::OnOffSet { src: ctx.src, on });
                    if changed {
                        self.publish_onoff();
                    }
                }
                if opcode == op::ONOFF_SET {
                    self.reply(ctx, op::ONOFF_STATUS, &[u8::from(self.onoff)]);
                }
            }
            _ => {}
        }
    }

    /// A Generic OnOff Server's state, to its publish address, if it has one.
    fn publish_onoff(&mut self) {
        let Some(pubs) = self.model(model::ONOFF_SRV).and_then(|m| m.publish) else {
            return;
        };
        let m = message(op::ONOFF_STATUS, &[u8::from(self.onoff)]);
        let ttl = if pubs.ttl == 0xff { None } else { Some(pubs.ttl) };
        self.send_access(pubs.address, SendKey::App(pubs.app_index), ttl, m.as_slice());
    }

    fn onoff_client(&mut self, ctx: &Ctx, opcode: u16, p: &[u8]) {
        if opcode == op::ONOFF_STATUS && (p.len() == 1 || p.len() == 3) && p[0] <= 1 {
            self.event(Event::OnOffStatus {
                src: ctx.src,
                on: p[0] == 1,
            });
        }
    }

    // A Configuration Client's and a Generic OnOff Client's messages.

    fn config_send(&mut self, node: u16, opcode: u16, params: &[u8]) -> bool {
        if self.model(model::CFG_CLI).is_none() || !is_unicast(node) {
            return false;
        }
        let m = message(opcode, params);
        self.send_access(node, SendKey::NodeDevice(node), None, m.as_slice())
    }

    /// Config AppKey Add to a node this provisioner made.
    pub fn cfg_app_key_add(&mut self, node: u16, net_index: u16, app_index: u16, key: &[u8; 16]) -> bool {
        let mut p = [0u8; 19];
        p[..3].copy_from_slice(&pack_indexes(net_index, app_index));
        p[3..].copy_from_slice(key);
        self.config_send(node, op::APP_KEY_ADD, &p)
    }

    /// Config Composition Data Get, page 0.
    pub fn cfg_comp_data_get(&mut self, node: u16) -> bool {
        self.config_send(node, op::COMP_DATA_GET, &[0])
    }

    /// Config Model App Bind, of a SIG model.
    pub fn cfg_mod_app_bind(&mut self, node: u16, element: u16, app_index: u16, model_id: u16) -> bool {
        let mut p = [0u8; 6];
        p[..2].copy_from_slice(&element.to_le_bytes());
        p[2..4].copy_from_slice(&app_index.to_le_bytes());
        p[4..].copy_from_slice(&model_id.to_le_bytes());
        self.config_send(node, op::MOD_APP_BIND, &p)
    }

    /// Config Model Subscription Add, of a SIG model, to a group.
    pub fn cfg_mod_sub_add(&mut self, node: u16, element: u16, group: u16, model_id: u16) -> bool {
        let mut p = [0u8; 6];
        p[..2].copy_from_slice(&element.to_le_bytes());
        p[2..4].copy_from_slice(&group.to_le_bytes());
        p[4..].copy_from_slice(&model_id.to_le_bytes());
        self.config_send(node, op::MOD_SUB_ADD, &p)
    }

    /// Config Relay Set.
    pub fn cfg_relay_set(&mut self, node: u16, on: bool) -> bool {
        self.config_send(node, op::RELAY_SET, &[u8::from(on), 0x12])
    }

    /// The key the Generic OnOff Client sends with: the first it's bound to.
    fn onoff_client_key(&self) -> Option<u16> {
        self.model(model::ONOFF_CLI)?.keys.iter().flatten().next().copied()
    }

    /// Generic OnOff Set, acknowledged or not, from the Generic OnOff Client, under the key it's bound to.
    pub fn onoff_set(&mut self, dst: u16, on: bool, tid: u8, acknowledged: bool) -> bool {
        let Some(index) = self.onoff_client_key() else {
            return false;
        };
        let opcode = if acknowledged {
            op::ONOFF_SET
        } else {
            op::ONOFF_SET_UNACK
        };
        let m = message(opcode, &[u8::from(on), tid]);
        self.send_access(dst, SendKey::App(index), None, m.as_slice())
    }

    /// Generic OnOff Get, from the Generic OnOff Client.
    pub fn onoff_get(&mut self, dst: u16) -> bool {
        let Some(index) = self.onoff_client_key() else {
            return false;
        };
        let m = message(op::ONOFF_GET, &[]);
        self.send_access(dst, SendKey::App(index), None, m.as_slice())
    }
}
