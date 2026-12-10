//! Provisioning, Mesh Protocol 5.4: the PDUs either end sends over a bearer, PB-ADV here, and the protocol's
//! arithmetic, from either end. FIPS P-256 elliptic curve Diffie-Hellman with AES-CMAC, algorithm 0
//! (`BTM_ECDH_P256_CMAC_AES128_AES_CCM`); no public key out of band; and no authentication, or a static OOB value.
//! A device that's given its network key this way is checked by both ends' confirmations, 5.4.2.4: each commits to
//! its random by AES-CMAC under a key from the ECDH secret, and the other checks the commitment once the random
//! comes, before anything secret goes.

use super::crypto::Crypto;
use crate::bluetooth::{Buf, Queue};

/// The provisioning PDUs' types, 5.4.1.
pub mod pdu {
    pub const INVITE: u8 = 0x00;
    pub const CAPABILITIES: u8 = 0x01;
    pub const START: u8 = 0x02;
    pub const PUBLIC_KEY: u8 = 0x03;
    pub const INPUT_COMPLETE: u8 = 0x04;
    pub const CONFIRMATION: u8 = 0x05;
    pub const RANDOM: u8 = 0x06;
    pub const DATA: u8 = 0x07;
    pub const COMPLETE: u8 = 0x08;
    pub const FAILED: u8 = 0x09;
}

/// Provisioning Failed's error codes, 5.4.4.
pub mod error {
    pub const INVALID_PDU: u8 = 0x01;
    pub const INVALID_FORMAT: u8 = 0x02;
    pub const UNEXPECTED_PDU: u8 = 0x03;
    pub const CONFIRMATION_FAILED: u8 = 0x04;
    pub const DECRYPTION_FAILED: u8 = 0x06;
    pub const UNEXPECTED_ERROR: u8 = 0x07;
    pub const CANNOT_ASSIGN_ADDRESSES: u8 = 0x08;
    pub const INVALID_DATA: u8 = 0x09;
}

/// The longest provisioning PDU: Public Key's type and 64 bytes.
pub const MAX_PDU: usize = 65;
pub type Pdu = Buf<MAX_PDU>;

/// What provisioning needs beside mesh's AES and AES-CMAC: P-256's public key for a secret and ECDH, as SMP's,
/// both x then y and most significant byte first, None for a secret that isn't a scalar or a key not on the curve;
/// and random bytes.
#[derive(Clone, Copy)]
pub struct ProvCrypto {
    pub mesh: Crypto,
    pub public_key: fn(&[u8; 32]) -> Option<[u8; 64]>,
    pub dh: fn(&[u8; 32], &[u8; 64]) -> Option<[u8; 32]>,
    pub random: fn(&mut [u8]),
}

/// What a device's given: Provisioning Data's fields, 5.4.2.5.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProvData {
    pub net_key: [u8; 16],
    pub key_index: u16,
    pub flags: u8,
    pub iv_index: u32,
    pub address: u16,
}

impl ProvData {
    fn to_bytes(self) -> [u8; 25] {
        let mut b = [0u8; 25];
        b[..16].copy_from_slice(&self.net_key);
        b[16..18].copy_from_slice(&self.key_index.to_be_bytes());
        b[18] = self.flags;
        b[19..23].copy_from_slice(&self.iv_index.to_be_bytes());
        b[23..].copy_from_slice(&self.address.to_be_bytes());
        b
    }

    fn from_bytes(b: &[u8; 25]) -> Self {
        Self {
            net_key: b[..16].try_into().unwrap_or([0; 16]),
            key_index: u16::from_be_bytes([b[16], b[17]]),
            flags: b[18],
            iv_index: u32::from_be_bytes([b[19], b[20], b[21], b[22]]),
            address: u16::from_be_bytes([b[23], b[24]]),
        }
    }
}

/// What a step of the protocol came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Nothing more, or the PDUs in [`Session::take`] to send.
    Continue,
    /// A device has been provisioned, with this data and device key, and has sent Provisioning Complete.
    Provisioned { data: ProvData, dev_key: [u8; 16] },
    /// A provisioner's device has said it's done: its device key, and how many elements it has.
    Complete { dev_key: [u8; 16], elements: u8 },
    /// It's over, with this error: a device has sent Provisioning Failed; a provisioner just stops.
    Failed(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Await {
    Invite,
    Capabilities,
    Start,
    PublicKey,
    Confirmation,
    Random,
    Data,
    Complete,
    Done,
}

/// The ConfirmationInputs' parts, 5.4.2.4: Invite's, Capabilities' and Start's parameters, then the provisioner's
/// public key and the device's.
const IN_INVITE: usize = 0;
const IN_CAPS: usize = 1;
const IN_START: usize = 12;
const IN_PK_PROV: usize = 17;
const IN_PK_DEV: usize = 81;
const INPUTS: usize = 145;

/// One provisioning, from either end. The provisioner's is started by [`Session::provisioner`], which sends Invite;
/// a device's waits for it.
#[derive(Clone, Copy)]
pub struct Session {
    provisioner: bool,
    state: Await,
    inputs: [u8; INPUTS],
    secret: [u8; 32],
    dh: [u8; 32],
    own_random: [u8; 16],
    peer_confirmation: [u8; 16],
    conf_salt: [u8; 16],
    conf_key: [u8; 16],
    auth: [u8; 16],
    dev_key: [u8; 16],
    session_key: [u8; 16],
    session_nonce: [u8; 13],
    /// A provisioner's: what it gives the device. A device's: nothing.
    data: Option<ProvData>,
    elements: u8,
    out: Queue<Pdu, 2>,
}

impl core::fmt::Debug for Session {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "Session {{ provisioner: {}, state: {:?} }}",
            self.provisioner, self.state
        )
    }
}

/// A Capabilities PDU's parameters for a device of `elements` elements, algorithm 0 only, no OOB public key, a
/// static OOB value if it has one, and no input or output.
pub fn capabilities(elements: u8, static_oob: bool) -> [u8; 11] {
    [elements, 0x00, 0x01, 0x00, u8::from(static_oob), 0, 0, 0, 0, 0, 0]
}

impl Session {
    pub const IDLE: Self = Self {
        provisioner: false,
        state: Await::Done,
        inputs: [0; INPUTS],
        secret: [0; 32],
        dh: [0; 32],
        own_random: [0; 16],
        peer_confirmation: [0; 16],
        conf_salt: [0; 16],
        conf_key: [0; 16],
        auth: [0; 16],
        dev_key: [0; 16],
        session_key: [0; 16],
        session_nonce: [0; 13],
        data: None,
        elements: 0,
        out: Queue::new(),
    };

    /// A device's, waiting for Invite, with its Capabilities; `auth` is its static OOB value, or zeros.
    pub fn device(caps: [u8; 11], auth: [u8; 16]) -> Self {
        let mut s = Self::IDLE;
        s.state = Await::Invite;
        s.inputs[IN_CAPS..IN_START].copy_from_slice(&caps);
        s.auth = auth;
        s
    }

    /// A provisioner's, giving `data` to the device, with `auth` as its static OOB value if it says it has one, or
    /// none: it sends Invite, with an attention timer of `attention` seconds.
    pub fn provisioner(data: ProvData, attention: u8, auth: Option<[u8; 16]>) -> Self {
        let mut s = Self::IDLE;
        s.provisioner = true;
        s.state = Await::Capabilities;
        s.data = Some(data);
        s.auth = auth.unwrap_or([0; 16]);
        s.inputs[IN_INVITE] = attention;
        s.send(&[pdu::INVITE, attention]);
        s
    }

    pub fn is_active(&self) -> bool {
        self.state != Await::Done
    }

    /// The next PDU to send.
    pub fn take(&mut self) -> Option<Pdu> {
        self.out.pop()
    }

    fn send(&mut self, bytes: &[u8]) {
        if let Some(p) = Buf::from_slice(bytes) {
            let _ = self.out.push(p);
        }
    }

    fn fail(&mut self, code: u8) -> Outcome {
        self.state = Await::Done;
        if !self.provisioner {
            self.send(&[pdu::FAILED, code]);
        }
        Outcome::Failed(code)
    }

    /// A key pair of its own: a random secret that's a scalar, and its public key, which goes in the inputs.
    fn make_key(&mut self, c: &ProvCrypto) -> Option<[u8; 64]> {
        for _ in 0..8 {
            (c.random)(&mut self.secret);
            if let Some(pk) = (c.public_key)(&self.secret) {
                let at = if self.provisioner { IN_PK_PROV } else { IN_PK_DEV };
                self.inputs[at..at + 64].copy_from_slice(&pk);
                return Some(pk);
            }
        }
        None
    }

    /// ECDH with the peer's key, and the confirmation's salt and key from it.
    fn agree(&mut self, c: &ProvCrypto) -> bool {
        let peer_at = if self.provisioner { IN_PK_DEV } else { IN_PK_PROV };
        let own_at = if self.provisioner { IN_PK_PROV } else { IN_PK_DEV };
        let mut peer = [0u8; 64];
        peer.copy_from_slice(&self.inputs[peer_at..peer_at + 64]);
        // A peer that sends this end's own key back is refused, as Zephyr refuses it: it would have the secret.
        if self.inputs[own_at..own_at + 64] == peer {
            return false;
        }
        let Some(dh) = (c.dh)(&self.secret, &peer) else {
            return false;
        };
        self.dh = dh;
        self.conf_salt = c.mesh.s1(&self.inputs);
        self.conf_key = c.mesh.k1(&self.dh, &self.conf_salt, b"prck");
        true
    }

    fn confirmation(&self, c: &ProvCrypto, random: &[u8; 16]) -> [u8; 16] {
        let mut m = [0u8; 32];
        m[..16].copy_from_slice(random);
        m[16..].copy_from_slice(&self.auth);
        (c.mesh.cmac)(&self.conf_key, &m)
    }

    /// The session key and nonce, and the device key, from both randoms, 5.4.2.5.
    fn session(&mut self, c: &ProvCrypto, peer_random: &[u8; 16]) -> ([u8; 16], [u8; 13]) {
        let (r_prov, r_dev) = if self.provisioner {
            (self.own_random, *peer_random)
        } else {
            (*peer_random, self.own_random)
        };
        let mut m = [0u8; 48];
        m[..16].copy_from_slice(&self.conf_salt);
        m[16..32].copy_from_slice(&r_prov);
        m[32..].copy_from_slice(&r_dev);
        let salt = c.mesh.s1(&m);
        let key = c.mesh.k1(&self.dh, &salt, b"prsk");
        let n = c.mesh.k1(&self.dh, &salt, b"prsn");
        let mut nonce = [0u8; 13];
        nonce.copy_from_slice(&n[3..]);
        self.dev_key = c.mesh.k1(&self.dh, &salt, b"prdk");
        (key, nonce)
    }

    /// A PDU from the peer.
    pub fn received(&mut self, c: &ProvCrypto, p: &[u8]) -> Outcome {
        let Some((&kind, params)) = p.split_first() else {
            return self.fail(error::INVALID_FORMAT);
        };
        if self.state == Await::Done {
            return Outcome::Continue;
        }
        if kind == pdu::FAILED && params.len() == 1 {
            self.state = Await::Done;
            return Outcome::Failed(params[0]);
        }
        if kind > pdu::FAILED || kind & 0xc0 != 0 {
            return self.fail(error::INVALID_PDU);
        }
        let expected = match self.state {
            Await::Invite => pdu::INVITE,
            Await::Capabilities => pdu::CAPABILITIES,
            Await::Start => pdu::START,
            Await::PublicKey => pdu::PUBLIC_KEY,
            Await::Confirmation => pdu::CONFIRMATION,
            Await::Random => pdu::RANDOM,
            Await::Data => pdu::DATA,
            Await::Complete => pdu::COMPLETE,
            Await::Done => return Outcome::Continue,
        };
        if kind != expected {
            return self.fail(error::UNEXPECTED_PDU);
        }
        let len_ok = match kind {
            pdu::INVITE => params.len() == 1,
            pdu::CAPABILITIES => params.len() == 11,
            pdu::START => params.len() == 5,
            pdu::PUBLIC_KEY => params.len() == 64,
            pdu::CONFIRMATION | pdu::RANDOM => params.len() == 16,
            pdu::DATA => params.len() == 33,
            _ => params.is_empty(),
        };
        if !len_ok {
            return self.fail(error::INVALID_FORMAT);
        }
        if self.provisioner {
            self.provisioner_step(c, kind, params)
        } else {
            self.device_step(c, kind, params)
        }
    }

    fn device_step(&mut self, c: &ProvCrypto, kind: u8, params: &[u8]) -> Outcome {
        match kind {
            pdu::INVITE => {
                self.inputs[IN_INVITE] = params[0];
                let mut caps = [pdu::CAPABILITIES; 12];
                caps[1..].copy_from_slice(&self.inputs[IN_CAPS..IN_START]);
                self.send(&caps);
                self.state = Await::Start;
            }
            pdu::START => {
                // Algorithm 0, no OOB public key, and no authentication or a static value if there is one.
                let static_oob = self.inputs[IN_CAPS + 4] & 1 != 0;
                let auth_ok = params[2] == 0 || (params[2] == 1 && static_oob);
                if params[0] != 0 || params[1] != 0 || !auth_ok || params[3] != 0 || params[4] != 0 {
                    return self.fail(error::INVALID_FORMAT);
                }
                if params[2] == 0 {
                    self.auth = [0; 16];
                }
                self.inputs[IN_START..IN_PK_PROV].copy_from_slice(params);
                self.state = Await::PublicKey;
            }
            pdu::PUBLIC_KEY => {
                self.inputs[IN_PK_PROV..IN_PK_DEV].copy_from_slice(params);
                let Some(pk) = self.make_key(c) else {
                    return self.fail(error::UNEXPECTED_ERROR);
                };
                if !self.agree(c) {
                    return self.fail(error::INVALID_FORMAT);
                }
                let mut out = [pdu::PUBLIC_KEY; 65];
                out[1..].copy_from_slice(&pk);
                self.send(&out);
                self.state = Await::Confirmation;
            }
            pdu::CONFIRMATION => {
                self.peer_confirmation.copy_from_slice(params);
                (c.random)(&mut self.own_random);
                let ours = self.confirmation(c, &self.own_random);
                // The provisioner's confirmation can't be this one's, which it would be if it were reflecting it.
                if ours == self.peer_confirmation {
                    return self.fail(error::CONFIRMATION_FAILED);
                }
                let mut out = [pdu::CONFIRMATION; 17];
                out[1..].copy_from_slice(&ours);
                self.send(&out);
                self.state = Await::Random;
            }
            pdu::RANDOM => {
                let peer: [u8; 16] = params.try_into().unwrap_or([0; 16]);
                if self.confirmation(c, &peer) != self.peer_confirmation || peer == self.own_random {
                    return self.fail(error::CONFIRMATION_FAILED);
                }
                let mut out = [pdu::RANDOM; 17];
                out[1..].copy_from_slice(&self.own_random);
                self.send(&out);
                (self.session_key, self.session_nonce) = self.session(c, &peer);
                self.state = Await::Data;
            }
            pdu::DATA => {
                let mut data = [0u8; 25];
                data.copy_from_slice(&params[..25]);
                if !c
                    .mesh
                    .ccm_open(&self.session_key, &self.session_nonce, &[], &mut data, &params[25..])
                {
                    return self.fail(error::DECRYPTION_FAILED);
                }
                let data = ProvData::from_bytes(&data);
                if !super::is_unicast(data.address) || data.key_index > 0x0fff {
                    return self.fail(error::INVALID_DATA);
                }
                self.send(&[pdu::COMPLETE]);
                self.state = Await::Done;
                return Outcome::Provisioned {
                    data,
                    dev_key: self.dev_key,
                };
            }
            _ => return self.fail(error::UNEXPECTED_PDU),
        }
        Outcome::Continue
    }

    fn provisioner_step(&mut self, c: &ProvCrypto, kind: u8, params: &[u8]) -> Outcome {
        match kind {
            pdu::CAPABILITIES => {
                // At least one element, and algorithm 0, which is all this end has; no OOB public key asked for.
                if params[0] == 0 || params[2] & 1 == 0 {
                    return self.fail(error::INVALID_FORMAT);
                }
                // Every element's address has to be unicast: the last no further than 0x7fff.
                let address = self.data.map_or(0, |d| d.address);
                if u32::from(address) + u32::from(params[0]) - 1 > 0x7fff {
                    return self.fail(error::CANNOT_ASSIGN_ADDRESSES);
                }
                self.elements = params[0];
                self.inputs[IN_CAPS..IN_START].copy_from_slice(params);
                let static_oob = params[4] & 1 != 0 && self.auth != [0; 16];
                let start = [0, 0, u8::from(static_oob), 0, 0];
                if !static_oob {
                    self.auth = [0; 16];
                }
                self.inputs[IN_START..IN_PK_PROV].copy_from_slice(&start);
                self.send(&[pdu::START, start[0], start[1], start[2], start[3], start[4]]);
                let Some(pk) = self.make_key(c) else {
                    return self.fail(error::UNEXPECTED_ERROR);
                };
                let mut out = [pdu::PUBLIC_KEY; 65];
                out[1..].copy_from_slice(&pk);
                self.send(&out);
                self.state = Await::PublicKey;
            }
            pdu::PUBLIC_KEY => {
                self.inputs[IN_PK_DEV..].copy_from_slice(params);
                if !self.agree(c) {
                    return self.fail(error::INVALID_FORMAT);
                }
                (c.random)(&mut self.own_random);
                let mut out = [pdu::CONFIRMATION; 17];
                out[1..].copy_from_slice(&self.confirmation(c, &self.own_random));
                self.send(&out);
                self.state = Await::Confirmation;
            }
            pdu::CONFIRMATION => {
                self.peer_confirmation.copy_from_slice(params);
                if self.confirmation(c, &self.own_random) == self.peer_confirmation {
                    return self.fail(error::CONFIRMATION_FAILED);
                }
                let mut out = [pdu::RANDOM; 17];
                out[1..].copy_from_slice(&self.own_random);
                self.send(&out);
                self.state = Await::Random;
            }
            pdu::RANDOM => {
                let peer: [u8; 16] = params.try_into().unwrap_or([0; 16]);
                // The device's random is what it committed to, before anything secret goes to it.
                let committed = self.confirmation(c, &peer) == self.peer_confirmation;
                if !committed || peer == self.own_random {
                    return self.fail(error::CONFIRMATION_FAILED);
                }
                let (key, nonce) = self.session(c, &peer);
                let Some(data) = self.data else {
                    return self.fail(error::UNEXPECTED_ERROR);
                };
                let mut out = [0u8; 34];
                out[0] = pdu::DATA;
                out[1..26].copy_from_slice(&data.to_bytes());
                let (d, mic) = out[1..].split_at_mut(25);
                c.mesh.ccm_seal(&key, &nonce, &[], d, mic);
                self.send(&out);
                self.state = Await::Complete;
            }
            pdu::COMPLETE => {
                self.state = Await::Done;
                return Outcome::Complete {
                    dev_key: self.dev_key,
                    elements: self.elements,
                };
            }
            _ => return self.fail(error::UNEXPECTED_PDU),
        }
        Outcome::Continue
    }
}
