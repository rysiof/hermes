//! The Security Manager Protocol, Vol 3 Part H: LE Secure Connections pairing by Just Works, from either end. Its
//! functions are f4, f5 and f6, of 2.2, over AES-CMAC, and keys are agreed by P-256's ECDH, which the caller gives,
//! as `kernel/crypto` has them and this crate has no cryptography of its own.
//!
//! Pairing is phase 1, the features of each, and phase 2, public keys, a commitment and its nonces, and each end's
//! check of the DHKey, after which both have the same LTK. The host then has the link encrypted with it, and if both
//! ends bond, phase 3 distributes keys over the encrypted link, 3.6.1: with LE Secure Connections only the identity
//! key, an IRK and an identity address, the responder's first, then the initiator's. See docs/DESIGN.md §7.67.
//!
//! The functions take their values most significant byte first, as 2.2 writes them, and PDUs carry them least
//! significant first.

use super::{Address, Buf};

pub mod code {
    pub const PAIRING_REQUEST: u8 = 0x01;
    pub const PAIRING_RESPONSE: u8 = 0x02;
    pub const PAIRING_CONFIRM: u8 = 0x03;
    pub const PAIRING_RANDOM: u8 = 0x04;
    pub const PAIRING_FAILED: u8 = 0x05;
    pub const ENCRYPTION_INFORMATION: u8 = 0x06;
    pub const CENTRAL_IDENTIFICATION: u8 = 0x07;
    pub const IDENTITY_INFORMATION: u8 = 0x08;
    pub const IDENTITY_ADDRESS_INFORMATION: u8 = 0x09;
    pub const SIGNING_INFORMATION: u8 = 0x0a;
    pub const SECURITY_REQUEST: u8 = 0x0b;
    pub const PAIRING_PUBLIC_KEY: u8 = 0x0c;
    pub const PAIRING_DHKEY_CHECK: u8 = 0x0d;
}

/// Pairing Failed's reasons, 3.5.5.
pub mod reason {
    pub const AUTHENTICATION_REQUIREMENTS: u8 = 0x03;
    pub const CONFIRM_VALUE_FAILED: u8 = 0x04;
    pub const PAIRING_NOT_SUPPORTED: u8 = 0x05;
    pub const ENCRYPTION_KEY_SIZE: u8 = 0x06;
    pub const COMMAND_NOT_SUPPORTED: u8 = 0x07;
    pub const UNSPECIFIED: u8 = 0x08;
    pub const INVALID_PARAMETERS: u8 = 0x0a;
    pub const DHKEY_CHECK_FAILED: u8 = 0x0b;
}

/// The keys of phase 3, as Pairing Request's and Response's key distribution fields have them: 3.6.1.
pub mod dist {
    pub const ENC_KEY: u8 = 1 << 0;
    pub const ID_KEY: u8 = 1 << 1;
    pub const SIGN_KEY: u8 = 1 << 2;
}

/// NoInputNoOutput, so Just Works.
const IO_CAPABILITY: u8 = 0x03;
/// Secure Connections, and no MITM protection, which Just Works can't give; and bonding, if this end bonds.
const AUTH_REQ: u8 = 0x08;
const AUTH_REQ_SC: u8 = 0x08;
const AUTH_REQ_BONDING: u8 = 0x01;
/// What this end distributes and takes: the identity key. With LE Secure Connections there's no LTK to give, and
/// nothing here signs.
const DISTRIBUTED: u8 = dist::ID_KEY;

/// What this end has to give in phase 3, and whether it bonds at all, `BT_BONDABLE`.
#[derive(Clone, Copy, Default, Debug)]
pub struct Local {
    pub bondable: bool,
    /// The identity resolving key, most significant byte first, and the identity address.
    pub irk: [u8; 16],
    pub identity: Address,
}

/// What phase 3 had from the peer: its identity key, if it gave one, the IRK most significant byte first.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PeerKeys {
    pub irk: Option<[u8; 16]>,
    pub identity: Option<Address>,
}
const MAX_KEY_SIZE: u8 = 16;
const MIN_KEY_SIZE: u8 = 7;

pub type SmpPdu = Buf<65>;

/// What pairing needs of cryptography: AES-CMAC with a 128-bit key, and P-256, its public key for a secret and
/// ECDH, both `x` then `y` and most significant byte first, with None for a secret that isn't a scalar or a
/// peer's key that isn't on the curve.
#[derive(Clone, Copy)]
pub struct Crypto {
    pub cmac: fn(&[u8; 16], &[u8]) -> [u8; 16],
    pub public_key: fn(&[u8; 32]) -> Option<[u8; 64]>,
    pub dh: fn(&[u8; 32], &[u8; 64]) -> Option<[u8; 32]>,
}

/// f4, 2.2.6: the commitment to a nonce `x` of the public keys' `x` coordinates `u` and `v`.
pub fn f4(c: &Crypto, u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], z: u8) -> [u8; 16] {
    let mut m = [0u8; 65];
    m[..32].copy_from_slice(u);
    m[32..64].copy_from_slice(v);
    m[64] = z;
    (c.cmac)(x, &m)
}

/// f5, 2.2.7: the MacKey and the LTK, from the DHKey `w`, the nonces, and the two addresses as 56 bits each, the
/// address's type first.
pub fn f5(c: &Crypto, w: &[u8; 32], n1: &[u8; 16], n2: &[u8; 16], a1: &[u8; 7], a2: &[u8; 7]) -> ([u8; 16], [u8; 16]) {
    const SALT: [u8; 16] = [
        0x6c, 0x88, 0x83, 0x91, 0xaa, 0xf5, 0xa5, 0x38, 0x60, 0x37, 0x0b, 0xdb, 0x5a, 0x60, 0x83, 0xbe,
    ];
    let t = (c.cmac)(&SALT, w);
    let mut m = [0u8; 53];
    m[1..5].copy_from_slice(b"btle");
    m[5..21].copy_from_slice(n1);
    m[21..37].copy_from_slice(n2);
    m[37..44].copy_from_slice(a1);
    m[44..51].copy_from_slice(a2);
    m[51..].copy_from_slice(&256u16.to_be_bytes());
    let mac_key = (c.cmac)(&t, &m);
    m[0] = 1;
    (mac_key, (c.cmac)(&t, &m))
}

/// f6, 2.2.8: a DHKey check value. Its eight arguments are the specification's.
#[allow(clippy::too_many_arguments)]
pub fn f6(
    c: &Crypto,
    w: &[u8; 16],
    n1: &[u8; 16],
    n2: &[u8; 16],
    r: &[u8; 16],
    io: &[u8; 3],
    a1: &[u8; 7],
    a2: &[u8; 7],
) -> [u8; 16] {
    let mut m = [0u8; 65];
    m[..16].copy_from_slice(n1);
    m[16..32].copy_from_slice(n2);
    m[32..48].copy_from_slice(r);
    m[48..51].copy_from_slice(io);
    m[51..58].copy_from_slice(a1);
    m[58..].copy_from_slice(a2);
    (c.cmac)(w, &m)
}

/// A public key's `x` coordinate.
fn x_of(key: &[u8; 64]) -> [u8; 32] {
    let mut x = [0; 32];
    x.copy_from_slice(&key[..32]);
    x
}

fn reversed<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    for (o, b) in out.iter_mut().zip(bytes.iter().rev()) {
        *o = *b;
    }
    out
}

/// An address as f5 and f6 take it: its type, then its six bytes, most significant first.
fn address56(a: Address) -> [u8; 7] {
    let mut out = [0; 7];
    out[0] = a.kind();
    out[1..].copy_from_slice(&reversed::<6>(&a.bytes));
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    /// The initiator's sent Pairing Request.
    Response,
    /// Waiting for the peer's public key.
    PublicKey,
    /// The initiator's waiting for the responder's commitment.
    Confirm,
    /// Waiting for the peer's nonce.
    Random,
    /// Waiting for the peer's DHKey check.
    DhKeyCheck,
    /// Paired, and waiting for the link to be encrypted.
    Done,
    /// Encrypted, and waiting for the peer's keys.
    Distributing,
    /// Each end's keys given.
    Distributed,
}

/// One pairing, from either end.
#[derive(Clone, Copy)]
pub struct Pairing {
    initiator: bool,
    crypto: Crypto,
    random: fn(&mut [u8]),
    phase: Phase,
    secret: [u8; 32],
    public: [u8; 64],
    peer_public: [u8; 64],
    dhkey: [u8; 32],
    /// This end's nonce and the peer's, most significant byte first.
    nonce: [u8; 16],
    peer_nonce: [u8; 16],
    peer_confirm: [u8; 16],
    /// Pairing Request's and Pairing Response's AuthReq, OOB and IO capability, as f6 takes them.
    io_initiator: [u8; 3],
    io_responder: [u8; 3],
    mac_key: [u8; 16],
    /// The key that phase 2 agreed, most significant byte first.
    pub ltk: [u8; 16],
    local: Local,
    /// Whether both ends bond, and the keys each gives: the initiator's and the responder's, as agreed in phase 1.
    pub bonding: bool,
    init_dist: u8,
    resp_dist: u8,
    /// The keys still to come from the peer, and what's come of them.
    expected: u8,
    pub peer_keys: PeerKeys,
}

fn pdu(code: u8, body: &[u8]) -> SmpPdu {
    let mut p = SmpPdu::new();
    p.push(code);
    p.extend(body);
    p
}

/// What a PDU from the peer comes to: up to two PDUs to answer with, in order, and the end of pairing, Ok or with
/// the reason it failed; or the end of phase 3, with what the peer gave.
#[derive(Clone, Copy, Default)]
pub struct Outcome {
    pub send: [Option<SmpPdu>; 2],
    pub result: Option<Result<(), u8>>,
    pub distributed: Option<PeerKeys>,
}

impl Outcome {
    fn nothing() -> Self {
        Self::default()
    }

    fn send(p: SmpPdu) -> Self {
        Self {
            send: [Some(p), None],
            ..Self::default()
        }
    }
}

fn failed(reason: u8) -> Outcome {
    Outcome {
        send: [Some(pdu(code::PAIRING_FAILED, &[reason])), None],
        result: Some(Err(reason)),
        distributed: None,
    }
}

impl Pairing {
    pub fn new(initiator: bool, crypto: Crypto, random: fn(&mut [u8])) -> Self {
        Self {
            initiator,
            crypto,
            random,
            phase: Phase::Idle,
            secret: [0; 32],
            public: [0; 64],
            peer_public: [0; 64],
            dhkey: [0; 32],
            nonce: [0; 16],
            peer_nonce: [0; 16],
            peer_confirm: [0; 16],
            io_initiator: [0; 3],
            io_responder: [0; 3],
            mac_key: [0; 16],
            ltk: [0; 16],
            local: Local::default(),
            bonding: false,
            init_dist: 0,
            resp_dist: 0,
            expected: 0,
            peer_keys: PeerKeys::default(),
        }
    }

    /// What this end gives in phase 3, and whether it bonds.
    pub fn with_keys(mut self, local: Local) -> Self {
        self.local = local;
        self
    }

    /// Whether phase 2's over, and the LTK agreed: whatever of phase 3 is still to come.
    pub fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done | Phase::Distributing | Phase::Distributed)
    }

    /// The link's encrypted with the LTK: phase 3 begins, the responder giving its keys at once, and the initiator
    /// once it has the responder's. Its outcome's `distributed` once there's nothing more to give or take.
    pub fn encrypted(&mut self) -> Outcome {
        if self.phase != Phase::Done {
            return Outcome::nothing();
        }
        self.phase = Phase::Distributing;
        self.expected = if self.initiator { self.resp_dist } else { self.init_dist };
        if self.initiator {
            self.initiator_turn()
        } else {
            // The responder's keys first, and if the initiator gives none, that's all.
            let mut o = self.give(self.resp_dist);
            o.distributed = self.responder_done().distributed;
            o
        }
    }

    /// This end's keys, `which` of them.
    fn give(&self, which: u8) -> Outcome {
        let mut o = Outcome::nothing();
        if which & dist::ID_KEY != 0 {
            o.send[0] = Some(pdu(code::IDENTITY_INFORMATION, &reversed::<16>(&self.local.irk)));
            let mut a = [0u8; 7];
            a[0] = self.local.identity.kind();
            a[1..].copy_from_slice(&self.local.identity.bytes);
            o.send[1] = Some(pdu(code::IDENTITY_ADDRESS_INFORMATION, &a));
        }
        o
    }

    /// The initiator, once the responder's keys are all in, gives its own, and that's the end of it.
    fn initiator_turn(&mut self) -> Outcome {
        if self.expected != 0 {
            return Outcome::nothing();
        }
        let mut o = self.give(self.init_dist);
        self.phase = Phase::Distributed;
        o.distributed = Some(self.peer_keys);
        o
    }

    /// The responder's had the initiator's keys: the end of it.
    fn responder_done(&mut self) -> Outcome {
        if self.expected != 0 {
            return Outcome::nothing();
        }
        self.phase = Phase::Distributed;
        Outcome {
            distributed: Some(self.peer_keys),
            ..Outcome::default()
        }
    }

    /// Phase 1's agreement on bonding and keys: each end's bit, and what both offer, 3.6.1.
    fn agree_keys(&mut self, peer_auth: u8, init_dist: u8, resp_dist: u8) {
        self.bonding = self.local.bondable && peer_auth & AUTH_REQ_BONDING != 0;
        let ours = if self.bonding { DISTRIBUTED } else { 0 };
        self.init_dist = init_dist & ours;
        self.resp_dist = resp_dist & ours;
    }

    /// A new key pair and nonce, from the random number generator.
    fn keys(&mut self) {
        loop {
            (self.random)(&mut self.secret);
            if let Some(public) = (self.crypto.public_key)(&self.secret) {
                self.public = public;
                break;
            }
        }
        (self.random)(&mut self.nonce);
    }

    fn auth_req(&self) -> u8 {
        AUTH_REQ | if self.local.bondable { AUTH_REQ_BONDING } else { 0 }
    }

    /// Pairing Request's or Response's body, the key distribution fields `init_dist` and `resp_dist`.
    fn features(&self, init_dist: u8, resp_dist: u8) -> [u8; 6] {
        [IO_CAPABILITY, 0, self.auth_req(), MAX_KEY_SIZE, init_dist, resp_dist]
    }

    /// The first PDU: Pairing Request from an initiator, Security Request from a responder.
    pub fn start(&mut self) -> SmpPdu {
        if !self.initiator {
            return pdu(code::SECURITY_REQUEST, &[self.auth_req()]);
        }
        self.keys();
        let offer = if self.local.bondable { DISTRIBUTED } else { 0 };
        let f = self.features(offer, offer);
        self.init_dist = offer;
        self.resp_dist = offer;
        self.io_initiator = [f[2], f[1], f[0]];
        self.phase = Phase::Response;
        pdu(code::PAIRING_REQUEST, &f)
    }

    fn public_key_pdu(&self) -> SmpPdu {
        let mut body = [0u8; 64];
        body[..32].copy_from_slice(&reversed::<32>(&self.public[..32]));
        body[32..].copy_from_slice(&reversed::<32>(&self.public[32..]));
        pdu(code::PAIRING_PUBLIC_KEY, &body)
    }

    /// Takes the peer's public key, and the DHKey with it, or the reason not to.
    fn take_public_key(&mut self, body: &[u8]) -> Result<(), u8> {
        let mut key = [0u8; 64];
        key[..32].copy_from_slice(&reversed::<32>(&body[..32]));
        key[32..].copy_from_slice(&reversed::<32>(&body[32..]));
        // Its own key reflected back would make the DHKey something an attacker knows the half of.
        if key == self.public {
            return Err(reason::INVALID_PARAMETERS);
        }
        self.dhkey = (self.crypto.dh)(&self.secret, &key).ok_or(reason::INVALID_PARAMETERS)?;
        self.peer_public = key;
        Ok(())
    }

    /// The initiator's and responder's addresses, nonces, public keys' `x` and IO capabilities, in that order.
    #[allow(clippy::type_complexity)]
    fn ends(&self, local: Address, peer: Address) -> ([u8; 7], [u8; 7], [u8; 16], [u8; 16]) {
        if self.initiator {
            (address56(local), address56(peer), self.nonce, self.peer_nonce)
        } else {
            (address56(peer), address56(local), self.peer_nonce, self.nonce)
        }
    }

    fn agree(&mut self, local: Address, peer: Address) {
        let (a, b, na, nb) = self.ends(local, peer);
        let (mac_key, ltk) = f5(&self.crypto, &self.dhkey, &na, &nb, &a, &b);
        self.mac_key = mac_key;
        self.ltk = ltk;
    }

    /// Ea, the initiator's check, or Eb, the responder's.
    fn check_value(&self, of_initiator: bool, local: Address, peer: Address) -> [u8; 16] {
        let (a, b, na, nb) = self.ends(local, peer);
        let r = [0u8; 16];
        if of_initiator {
            f6(&self.crypto, &self.mac_key, &na, &nb, &r, &self.io_initiator, &a, &b)
        } else {
            f6(&self.crypto, &self.mac_key, &nb, &na, &r, &self.io_responder, &b, &a)
        }
    }

    /// A PDU from the peer, on a connection between `local` and `peer`.
    pub fn receive(&mut self, p: &[u8], local: Address, peer: Address) -> Outcome {
        let Some((&code, body)) = p.split_first() else {
            return Outcome::nothing();
        };
        let expect = |len: usize| body.len() == len;
        match (code, self.phase, self.initiator) {
            (code::PAIRING_FAILED, _, _) => {
                self.phase = Phase::Idle;
                Outcome {
                    result: Some(Err(body.first().copied().unwrap_or(reason::UNSPECIFIED))),
                    ..Outcome::default()
                }
            }
            // Phase 3: the peer's identity key, the IRK then the address, only if it was agreed.
            (code::IDENTITY_INFORMATION, Phase::Distributing, _)
                if expect(16) && self.expected & dist::ID_KEY != 0 && self.peer_keys.irk.is_none() =>
            {
                self.peer_keys.irk = Some(reversed(body));
                Outcome::nothing()
            }
            (code::IDENTITY_ADDRESS_INFORMATION, Phase::Distributing, initiator)
                if expect(7) && self.peer_keys.irk.is_some() && self.expected & dist::ID_KEY != 0 =>
            {
                let mut a = [0u8; 6];
                a.copy_from_slice(&body[1..]);
                self.peer_keys.identity = Some(Address::new(a, body[0] & 1 != 0));
                self.expected &= !dist::ID_KEY;
                if initiator {
                    self.initiator_turn()
                } else {
                    self.responder_done()
                }
            }
            (code::SECURITY_REQUEST, Phase::Idle, true) if expect(1) => Outcome::send(self.start()),
            // Asked for what's already under way, as when both ends start at once: 3.4.
            (code::SECURITY_REQUEST, _, true) => Outcome::nothing(),
            (code::PAIRING_REQUEST, Phase::Idle, false) if expect(6) => {
                // Only LE Secure Connections, with a key of a size it can have.
                if body[2] & AUTH_REQ_SC == 0 {
                    return failed(reason::AUTHENTICATION_REQUIREMENTS);
                }
                if !(MIN_KEY_SIZE..=MAX_KEY_SIZE).contains(&body[3]) {
                    return failed(reason::ENCRYPTION_KEY_SIZE);
                }
                self.keys();
                self.agree_keys(body[2], body[4], body[5]);
                let f = self.features(self.init_dist, self.resp_dist);
                self.io_initiator = [body[2], body[1], body[0]];
                self.io_responder = [f[2], f[1], f[0]];
                self.phase = Phase::PublicKey;
                Outcome::send(pdu(code::PAIRING_RESPONSE, &f))
            }
            (code::PAIRING_RESPONSE, Phase::Response, true) if expect(6) => {
                if body[2] & AUTH_REQ_SC == 0 {
                    return failed(reason::AUTHENTICATION_REQUIREMENTS);
                }
                if !(MIN_KEY_SIZE..=MAX_KEY_SIZE).contains(&body[3]) {
                    return failed(reason::ENCRYPTION_KEY_SIZE);
                }
                self.io_responder = [body[2], body[1], body[0]];
                // The responder can only take away from what was offered.
                self.agree_keys(body[2], body[4] & self.init_dist, body[5] & self.resp_dist);
                self.phase = Phase::PublicKey;
                Outcome::send(self.public_key_pdu())
            }
            (code::PAIRING_PUBLIC_KEY, Phase::PublicKey, initiator) if expect(64) => {
                if let Err(r) = self.take_public_key(body) {
                    return failed(r);
                }
                if initiator {
                    self.phase = Phase::Confirm;
                    Outcome::nothing()
                } else {
                    // The responder's key, and its commitment to its nonce: Cb = f4(PKbx, PKax, Nb, 0).
                    let confirm = f4(
                        &self.crypto,
                        &x_of(&self.public),
                        &x_of(&self.peer_public),
                        &self.nonce,
                        0,
                    );
                    self.phase = Phase::Random;
                    let commitment = pdu(code::PAIRING_CONFIRM, &reversed::<16>(&confirm));
                    Outcome {
                        send: [Some(self.public_key_pdu()), Some(commitment)],
                        ..Outcome::default()
                    }
                }
            }
            (code::PAIRING_CONFIRM, Phase::Confirm, true) if expect(16) => {
                self.peer_confirm = reversed(body);
                self.phase = Phase::Random;
                Outcome::send(pdu(code::PAIRING_RANDOM, &reversed::<16>(&self.nonce)))
            }
            (code::PAIRING_RANDOM, Phase::Random, true) if expect(16) => {
                self.peer_nonce = reversed(body);
                let expected = f4(
                    &self.crypto,
                    &x_of(&self.peer_public),
                    &x_of(&self.public),
                    &self.peer_nonce,
                    0,
                );
                if expected != self.peer_confirm {
                    return failed(reason::CONFIRM_VALUE_FAILED);
                }
                self.agree(local, peer);
                self.phase = Phase::DhKeyCheck;
                let ea = self.check_value(true, local, peer);
                Outcome::send(pdu(code::PAIRING_DHKEY_CHECK, &reversed::<16>(&ea)))
            }
            (code::PAIRING_RANDOM, Phase::Random, false) if expect(16) => {
                self.peer_nonce = reversed(body);
                self.agree(local, peer);
                self.phase = Phase::DhKeyCheck;
                Outcome::send(pdu(code::PAIRING_RANDOM, &reversed::<16>(&self.nonce)))
            }
            (code::PAIRING_DHKEY_CHECK, Phase::DhKeyCheck, initiator) if expect(16) => {
                let check: [u8; 16] = reversed(body);
                if check != self.check_value(!initiator, local, peer) {
                    return failed(reason::DHKEY_CHECK_FAILED);
                }
                self.phase = Phase::Done;
                if initiator {
                    Outcome {
                        result: Some(Ok(())),
                        ..Outcome::default()
                    }
                } else {
                    let eb = self.check_value(false, local, peer);
                    Outcome {
                        send: [Some(pdu(code::PAIRING_DHKEY_CHECK, &reversed::<16>(&eb))), None],
                        result: Some(Ok(())),
                        distributed: None,
                    }
                }
            }
            // What comes out of order, or the wrong length, ends it: a key not agreed on among it.
            (code::PAIRING_REQUEST..=code::PAIRING_DHKEY_CHECK, _, _) => {
                self.phase = Phase::Idle;
                failed(reason::UNSPECIFIED)
            }
            _ => failed(reason::COMMAND_NOT_SUPPORTED),
        }
    }
}

#[cfg(test)]
mod tests;
