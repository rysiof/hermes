//! WireGuard (Donenfeld's whitepaper, "WireGuard: Next Generation Kernel Network Tunnel"), with one peer and nothing to
//! do with sockets: datagrams from the peer go in by `receive`, handshake messages and data to send come out, and the
//! timers are asked by `tick` with the time. `hermes::net::wireguard` puts a UDP socket under it.
//!
//! After Zephyr's `subsys/net/lib/wireguard`, which is a virtual interface with several peers; here one peer and
//! the inner packets handed to the application as they are:
//!
//! - Noise_IKpsk2 with X25519, ChaCha20-Poly1305 and BLAKE2s, as initiator and responder, with a preshared key.
//! - MAC1 on every handshake message, checked before anything else is done with one; under load (`set_under_load`)
//!   MAC2 too, from a cookie this end sends in a cookie reply, encrypted by XChaCha20-Poly1305 to the MAC1 it
//!   answers; and the cookie a peer sends, used for the next initiation.
//! - An initiation's timestamp has to be later than the last taken from the peer, so that one can't be replayed.
//! - Transport data with a counter as its nonce, checked against a window of 2048 counters (RFC 6479's), and only
//!   once it's authentic; a counter past REJECT_AFTER_MESSAGES never taken.
//! - The timers of §6: a handshake sent again after REKEY_TIMEOUT for up to REKEY_ATTEMPT_TIME, a new one after
//!   REKEY_AFTER_TIME or REKEY_AFTER_MESSAGES, keys dropped after REJECT_AFTER_TIME, a keepalive after
//!   KEEPALIVE_TIMEOUT of receiving with nothing sent. A responder's session is only used once the initiator has
//!   sent on it.

#[cfg(test)]
mod tests;

use crate::aead::{Aead, ChaCha20Poly1305, TAG_LEN};
use crate::blake2s::{hash, hmac, mac};
use crate::x25519::SecretKey;
use zeroize::{Zeroize, Zeroizing};

/// A key, chaining key or DH output, wiped when it's dropped.
type Key = Zeroizing<[u8; 32]>;

const CONSTRUCTION: &[u8] = b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";
const LABEL_MAC1: &[u8] = b"mac1----";
const LABEL_COOKIE: &[u8] = b"cookie--";

pub const MESSAGE_INITIATION: u8 = 1;
pub const MESSAGE_RESPONSE: u8 = 2;
pub const MESSAGE_COOKIE: u8 = 3;
pub const MESSAGE_DATA: u8 = 4;
pub const INITIATION_LEN: usize = 148;
pub const RESPONSE_LEN: usize = 92;
pub const COOKIE_LEN: usize = 64;
/// A data message's header and tag.
pub const DATA_OVERHEAD: usize = 16 + TAG_LEN;

/// The whitepaper's §6 constants, in milliseconds where they're times.
pub const REKEY_AFTER_MESSAGES: u64 = 1 << 60;
pub const REJECT_AFTER_MESSAGES: u64 = u64::MAX - (1 << 13);
pub const REKEY_AFTER_TIME: u64 = 120_000;
pub const REJECT_AFTER_TIME: u64 = 180_000;
pub const REKEY_ATTEMPT_TIME: u64 = 90_000;
pub const REKEY_TIMEOUT: u64 = 5_000;
pub const KEEPALIVE_TIMEOUT: u64 = 10_000;
/// How long a cookie's good for, and how often the secret behind this end's changes.
const COOKIE_LIFETIME: u64 = 120_000;
/// Counters a session remembers having had.
const WINDOW: u64 = 2048;

/// Why a datagram was dropped, or something couldn't be done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WgError {
    /// Not a WireGuard message, or the wrong length for its type.
    Malformed,
    /// MAC1 isn't right: dropped before anything else.
    BadMac1,
    /// Under load, and without a MAC2 from a cookie of this end's: a cookie reply's been made.
    NeedsCookie,
    /// Its authentication, or a key it should have, failed.
    Unauthentic,
    /// An initiation not later than the last, or a counter already taken or too old.
    Replay,
    /// For an index this end has no session or handshake of.
    UnknownIndex,
    /// An initiation from a static key that isn't the peer's: told apart before the second DH, which would fail it
    /// anyway.
    UnknownPeer,
    /// No session to send with: a handshake's needed.
    NoSession,
    /// The output's too small.
    TooSmall,
}

/// One peer's keys.
#[derive(Clone)]
pub struct Config {
    pub private_key: [u8; 32],
    pub peer_public_key: [u8; 32],
    /// Zeros if there's none.
    pub preshared_key: [u8; 32],
}

/// What a datagram came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Received<'d> {
    /// Nothing to do: a handshake finished as initiator, or a cookie was taken. The initiator sends next, a
    /// keepalive if it has nothing else.
    Nothing,
    /// A handshake message to send back, in `reply`: a response, or a cookie reply.
    Reply(usize),
    /// An inner packet, decrypted in place: empty for a keepalive.
    Packet(&'d [u8]),
}

/// What the timers want done (`tick`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Send a handshake initiation (`initiate`).
    Initiate,
    /// Send a keepalive: `encrypt` of nothing.
    Keepalive,
}

/// The counters a session has taken, RFC 6479's way: a bitmap of the last `WINDOW`, and the next past them all.
#[derive(Clone)]
struct Replay {
    bits: [u64; (WINDOW / 64) as usize],
    next: u64,
}

impl Replay {
    const fn new() -> Self {
        Self {
            bits: [0; (WINDOW / 64) as usize],
            next: 0,
        }
    }

    fn bit(counter: u64) -> (usize, u64) {
        let index = counter % WINDOW;
        ((index / 64) as usize, 1 << (index % 64))
    }

    /// Whether `counter` could be taken: not too old, not taken, and not past the limit.
    fn allows(&self, counter: u64) -> bool {
        if counter >= REJECT_AFTER_MESSAGES {
            return false;
        }
        if counter >= self.next {
            return true;
        }
        if counter + WINDOW < self.next {
            return false;
        }
        let (word, mask) = Self::bit(counter);
        self.bits[word] & mask == 0
    }

    /// Takes `counter`, which `allows`.
    fn take(&mut self, counter: u64) {
        if counter >= self.next {
            if counter - self.next >= WINDOW {
                self.bits = [0; (WINDOW / 64) as usize];
            } else {
                for skipped in self.next..counter {
                    let (word, mask) = Self::bit(skipped);
                    self.bits[word] &= !mask;
                }
            }
            self.next = counter + 1;
        }
        let (word, mask) = Self::bit(counter);
        self.bits[word] |= mask;
    }
}

/// Transport keys and their counters.
struct Session {
    local_index: u32,
    remote_index: u32,
    send: ChaCha20Poly1305,
    receive: ChaCha20Poly1305,
    send_counter: u64,
    replay: Replay,
    created: u64,
    initiator: bool,
}

/// A handshake this end started.
struct Initiation {
    local_index: u32,
    chaining: Key,
    hash: [u8; 32],
    ephemeral: SecretKey,
    /// When this attempt was sent, and when the first of them was.
    sent: u64,
    started: u64,
    /// The MAC1 it went with, which a cookie reply to it is bound to.
    mac1: [u8; 16],
    /// A cookie's come for it: it goes again now, with MAC2.
    resend: bool,
}

/// One peer: the handshake, the sessions, the cookies and the timers.
pub struct Tunnel {
    private: SecretKey,
    public: [u8; 32],
    peer_public: [u8; 32],
    psk: [u8; 32],
    /// HASH(LABEL_MAC1 || public key): the peer's, for what this end sends, and this end's, for what it receives.
    mac1_to_peer: [u8; 32],
    mac1_to_us: [u8; 32],
    /// HASH(LABEL_COOKIE || public key), the keys of cookie replies, each way.
    cookie_from_peer: [u8; 32],
    cookie_to_peer: [u8; 32],
    /// The precomputed DH of the two static keys.
    static_shared: [u8; 32],
    initiation: Option<Initiation>,
    current: Option<Session>,
    previous: Option<Session>,
    /// A responder's session, until the initiator sends on it.
    next: Option<Session>,
    /// The latest initiation timestamp taken from the peer.
    last_timestamp: [u8; 12],
    /// A cookie from the peer, and when.
    cookie: Option<([u8; 16], u64)>,
    /// The last response this end sent: its index and MAC1, which a cookie reply to it is bound to.
    response: Option<(u32, [u8; 16])>,
    under_load: bool,
    cookie_secret: [u8; 32],
    cookie_secret_at: Option<u64>,
    last_sent: u64,
    last_received: Option<u64>,
    index_counter: u32,
}

fn kdf1(key: &[u8; 32], input: &[u8]) -> Key {
    let t0 = Key::new(hmac(key, &[input]));
    Key::new(hmac(&t0[..], &[&[1]]))
}

fn kdf2(key: &[u8; 32], input: &[u8]) -> (Key, Key) {
    let t0 = Key::new(hmac(key, &[input]));
    let t1 = Key::new(hmac(&t0[..], &[&[1]]));
    let t2 = Key::new(hmac(&t0[..], &[&t1[..], &[2]]));
    (t1, t2)
}

fn kdf3(key: &[u8; 32], input: &[u8]) -> (Key, Key, Key) {
    let t0 = Key::new(hmac(key, &[input]));
    let t1 = Key::new(hmac(&t0[..], &[&[1]]));
    let t2 = Key::new(hmac(&t0[..], &[&t1[..], &[2]]));
    let t3 = Key::new(hmac(&t0[..], &[&t2[..], &[3]]));
    (t1, t2, t3)
}

fn nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// Seals `data` in place with counter 0 and `aad`, the tag after it.
fn seal(key: &[u8; 32], aad: &[u8], data: &mut [u8]) {
    let (body, tag) = data.split_at_mut(data.len() - TAG_LEN);
    tag.copy_from_slice(&ChaCha20Poly1305::new(key).seal(&nonce(0), aad, body));
}

fn open(key: &[u8; 32], aad: &[u8], data: &mut [u8]) -> Result<(), WgError> {
    let (body, tag) = data.split_at_mut(data.len() - TAG_LEN);
    let tag: &[u8; TAG_LEN] = (&*tag).try_into().unwrap();
    ChaCha20Poly1305::new(key)
        .open(&nonce(0), aad, body, tag)
        .map_err(|_| WgError::Unauthentic)
}

/// XChaCha20-Poly1305, for cookie replies: HChaCha20 to a subkey, then ChaCha20-Poly1305 with the nonce's last 8.
fn xaead(key: &[u8; 32], nonce: &[u8; 24], aad: &[u8], data: &mut [u8], seal: bool) -> Result<(), WgError> {
    let subkey = hchacha20(key, nonce[..16].try_into().unwrap());
    let mut inner = [0; 12];
    inner[4..].copy_from_slice(&nonce[16..]);
    let aead = ChaCha20Poly1305::new(&subkey);
    let (body, tag) = data.split_at_mut(data.len() - TAG_LEN);
    if seal {
        tag.copy_from_slice(&aead.seal(&inner, aad, body));
        Ok(())
    } else {
        let tag: &[u8; TAG_LEN] = (&*tag).try_into().unwrap();
        aead.open(&inner, aad, body, tag).map_err(|_| WgError::Unauthentic)
    }
}

/// HChaCha20 (draft-irtf-cfrg-xchacha §2.2): ChaCha20's rounds on the key and 16 bytes of nonce, and the first and
/// last rows out.
pub fn hchacha20(key: &[u8; 32], input: &[u8; 16]) -> [u8; 32] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().unwrap());
    }
    for i in 0..4 {
        state[12 + i] = u32::from_le_bytes(input[4 * i..4 * i + 4].try_into().unwrap());
    }
    let quarter = |s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize| {
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(7);
    };
    for _ in 0..10 {
        quarter(&mut state, 0, 4, 8, 12);
        quarter(&mut state, 1, 5, 9, 13);
        quarter(&mut state, 2, 6, 10, 14);
        quarter(&mut state, 3, 7, 11, 15);
        quarter(&mut state, 0, 5, 10, 15);
        quarter(&mut state, 1, 6, 11, 12);
        quarter(&mut state, 2, 7, 8, 13);
        quarter(&mut state, 3, 4, 9, 14);
    }
    let mut out = [0; 32];
    for (i, word) in state[..4].iter().chain(&state[12..]).enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

impl Tunnel {
    /// A tunnel to one peer. Fails if the peer's key is a low-order point, as DH with it would be.
    pub fn new(config: &Config) -> Result<Self, WgError> {
        let private = SecretKey::from_bytes(config.private_key);
        let public = private.public_key();
        let static_shared = private
            .diffie_hellman(&config.peer_public_key)
            .map_err(|_| WgError::Unauthentic)?;
        Ok(Self {
            public,
            peer_public: config.peer_public_key,
            psk: config.preshared_key,
            mac1_to_peer: hash(&[LABEL_MAC1, &config.peer_public_key]),
            mac1_to_us: hash(&[LABEL_MAC1, &public]),
            cookie_from_peer: hash(&[LABEL_COOKIE, &config.peer_public_key]),
            cookie_to_peer: hash(&[LABEL_COOKIE, &public]),
            static_shared,
            private,
            initiation: None,
            current: None,
            previous: None,
            next: None,
            last_timestamp: [0; 12],
            cookie: None,
            response: None,
            under_load: false,
            cookie_secret: [0; 32],
            cookie_secret_at: None,
            last_sent: 0,
            last_received: None,
            index_counter: 0,
        })
    }

    /// This end's public key.
    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    /// Whether there's a session to send with.
    pub fn has_session(&self) -> bool {
        self.current.is_some()
    }

    /// Demands MAC2 of initiations and responses, as under load (whitepaper §5.4.7).
    pub fn set_under_load(&mut self, on: bool) {
        self.under_load = on;
    }

    fn new_index(&mut self, random: u32) -> u32 {
        self.index_counter = self.index_counter.wrapping_add(1);
        random ^ self.index_counter.rotate_left(16)
    }

    /// Fills in MAC1 and MAC2 at the end of a handshake message, as the peer will check them.
    fn macs(&self, message: &mut [u8], now: u64) -> [u8; 16] {
        let length = message.len();
        let mac1 = mac(&self.mac1_to_peer, &message[..length - 32]);
        message[length - 32..length - 16].copy_from_slice(&mac1);
        let mac2 = match self.cookie {
            Some((cookie, at)) if now.saturating_sub(at) < COOKIE_LIFETIME => mac(&cookie, &message[..length - 16]),
            _ => [0; 16],
        };
        message[length - 16..].copy_from_slice(&mac2);
        mac1
    }

    /// A handshake initiation (§5.4.2) into `out`, with `random` for the ephemeral key and the index, `now` for the
    /// timers and `timestamp`, TAI64N, which has to be later than any before it to the same peer.
    pub fn initiate(&mut self, now: u64, timestamp: [u8; 12], random: [u8; 36], out: &mut [u8; INITIATION_LEN]) {
        let ephemeral = SecretKey::from_bytes(random[..32].try_into().unwrap());
        let local_index = self.new_index(u32::from_le_bytes(random[32..].try_into().unwrap()));
        let ephemeral_public = ephemeral.public_key();
        let mut chaining = Key::new(hash(&[CONSTRUCTION]));
        let mut h = hash(&[&chaining[..], IDENTIFIER]);
        h = hash(&[&h, &self.peer_public]);
        chaining = kdf1(&chaining, &ephemeral_public);
        h = hash(&[&h, &ephemeral_public]);
        out.fill(0);
        out[0] = MESSAGE_INITIATION;
        out[4..8].copy_from_slice(&local_index.to_le_bytes());
        out[8..40].copy_from_slice(&ephemeral_public);
        let shared = Key::new(ephemeral.diffie_hellman(&self.peer_public).unwrap_or([0; 32]));
        let (c, key) = kdf2(&chaining, &shared[..]);
        chaining = c;
        out[40..72].copy_from_slice(&self.public);
        seal(&key, &h, &mut out[40..88]);
        h = hash(&[&h, &out[40..88]]);
        let (c, key) = kdf2(&chaining, &self.static_shared);
        chaining = c;
        out[88..100].copy_from_slice(&timestamp);
        seal(&key, &h, &mut out[88..116]);
        h = hash(&[&h, &out[88..116]]);
        let mac1 = self.macs(out, now);
        let started = match &self.initiation {
            Some(old) if now.saturating_sub(old.started) < REKEY_ATTEMPT_TIME => old.started,
            _ => now,
        };
        self.initiation = Some(Initiation {
            local_index,
            chaining,
            hash: h,
            ephemeral,
            sent: now,
            started,
            mac1,
            resend: false,
        });
        self.last_sent = now;
    }

    /// Takes a datagram from the peer, from `source` (its address, for a cookie), at `now`.
    pub fn receive<'d>(
        &mut self,
        now: u64,
        source: &[u8],
        datagram: &'d mut [u8],
        random: [u8; 60],
        reply: &mut [u8; INITIATION_LEN],
    ) -> Result<Received<'d>, WgError> {
        let Some(&kind) = datagram.first() else {
            return Err(WgError::Malformed);
        };
        if datagram.len() < 4 || datagram[1..4] != [0, 0, 0] {
            return Err(WgError::Malformed);
        }
        match (kind, datagram.len()) {
            (MESSAGE_INITIATION, INITIATION_LEN) => {
                self.check_macs(now, source, datagram, random[36..].try_into().unwrap(), reply)?;
                self.respond(now, datagram, random[..36].try_into().unwrap(), reply)
            }
            (MESSAGE_RESPONSE, RESPONSE_LEN) => {
                self.check_macs(now, source, datagram, random[36..].try_into().unwrap(), reply)?;
                self.on_response(now, datagram)
            }
            (MESSAGE_COOKIE, COOKIE_LEN) => self.on_cookie(now, datagram),
            (MESSAGE_DATA, length) if length >= DATA_OVERHEAD => self.on_data(now, datagram),
            _ => Err(WgError::Malformed),
        }
    }

    /// MAC1 always, and under load MAC2, which if it's missing or wrong gets a cookie reply into `reply`.
    fn check_macs(
        &mut self,
        now: u64,
        source: &[u8],
        message: &[u8],
        random: [u8; 24],
        reply: &mut [u8; INITIATION_LEN],
    ) -> Result<(), WgError> {
        let length = message.len();
        let mac1: [u8; 16] = message[length - 32..length - 16].try_into().unwrap();
        if !crate::ct::eq(&mac(&self.mac1_to_us, &message[..length - 32]), &mac1) {
            return Err(WgError::BadMac1);
        }
        if !self.under_load {
            return Ok(());
        }
        if self
            .cookie_secret_at
            .is_none_or(|at| now.saturating_sub(at) >= COOKIE_LIFETIME)
        {
            // A new secret: the old cookies are no longer good.
            self.cookie_secret = hash(&[&random, &now.to_le_bytes(), &self.public]);
            self.cookie_secret_at = Some(now);
        }
        let cookie = mac(&self.cookie_secret, source);
        if crate::ct::eq(&mac(&cookie, &message[..length - 16]), &message[length - 16..]) {
            return Ok(());
        }
        // A cookie reply (§5.4.7), to the sender's index, bound to the MAC1 it came with.
        reply[..COOKIE_LEN].fill(0);
        reply[0] = MESSAGE_COOKIE;
        reply[4..8].copy_from_slice(&message[4..8]);
        reply[8..32].copy_from_slice(&random);
        reply[32..48].copy_from_slice(&cookie);
        xaead(&self.cookie_to_peer, &random, &mac1, &mut reply[32..64], true)?;
        Err(WgError::NeedsCookie)
    }

    /// The responder's side (§5.4.3): checks the initiation, and makes a response into `reply`.
    fn respond<'d>(
        &mut self,
        now: u64,
        message: &mut [u8],
        random: [u8; 36],
        reply: &mut [u8; INITIATION_LEN],
    ) -> Result<Received<'d>, WgError> {
        let sender = u32_at(message, 4);
        let initiator_ephemeral: [u8; 32] = message[8..40].try_into().unwrap();
        let mut chaining = Key::new(hash(&[CONSTRUCTION]));
        let mut h = hash(&[&chaining[..], IDENTIFIER]);
        h = hash(&[&h, &self.public]);
        chaining = kdf1(&chaining, &initiator_ephemeral);
        h = hash(&[&h, &initiator_ephemeral]);
        let shared = Key::new(
            self.private
                .diffie_hellman(&initiator_ephemeral)
                .map_err(|_| WgError::Unauthentic)?,
        );
        let (c, key) = kdf2(&chaining, &shared[..]);
        chaining = c;
        let static_sealed: [u8; 48] = message[40..88].try_into().unwrap();
        let mut static_key = static_sealed;
        open(&key, &h, &mut static_key)?;
        // The initiator has to be the one peer this tunnel is to.
        if !crate::ct::eq(&static_key[..32], &self.peer_public) {
            return Err(WgError::UnknownPeer);
        }
        h = hash(&[&h, &static_sealed]);
        let (c, key) = kdf2(&chaining, &self.static_shared);
        chaining = c;
        let timestamp_sealed: [u8; 28] = message[88..116].try_into().unwrap();
        let mut timestamp = timestamp_sealed;
        open(&key, &h, &mut timestamp)?;
        h = hash(&[&h, &timestamp_sealed]);
        // Not later than the last is a replay (§5.1): TAI64N compares as bytes.
        let timestamp: [u8; 12] = timestamp[..12].try_into().unwrap();
        if timestamp <= self.last_timestamp {
            return Err(WgError::Replay);
        }
        self.last_timestamp = timestamp;

        let ephemeral = SecretKey::from_bytes(random[..32].try_into().unwrap());
        let ephemeral_public = ephemeral.public_key();
        let local_index = self.new_index(u32::from_le_bytes(random[32..].try_into().unwrap()));
        reply[..RESPONSE_LEN].fill(0);
        reply[0] = MESSAGE_RESPONSE;
        reply[4..8].copy_from_slice(&local_index.to_le_bytes());
        reply[8..12].copy_from_slice(&sender.to_le_bytes());
        reply[12..44].copy_from_slice(&ephemeral_public);
        chaining = kdf1(&chaining, &ephemeral_public);
        h = hash(&[&h, &ephemeral_public]);
        let ee = Key::new(
            ephemeral
                .diffie_hellman(&initiator_ephemeral)
                .map_err(|_| WgError::Unauthentic)?,
        );
        chaining = kdf1(&chaining, &ee[..]);
        let se = Key::new(
            ephemeral
                .diffie_hellman(&self.peer_public)
                .map_err(|_| WgError::Unauthentic)?,
        );
        chaining = kdf1(&chaining, &se[..]);
        let (c, tau, key) = kdf3(&chaining, &self.psk);
        chaining = c;
        h = hash(&[&h, &tau[..]]);
        seal(&key, &h, &mut reply[44..60]);
        let (initiator_send, initiator_receive) = kdf2(&chaining, &[]);
        let mac1 = self.macs(&mut reply[..RESPONSE_LEN], now);
        self.response = Some((local_index, mac1));
        self.next = Some(Session {
            local_index,
            remote_index: sender,
            send: ChaCha20Poly1305::new(&initiator_receive),
            receive: ChaCha20Poly1305::new(&initiator_send),
            send_counter: 0,
            replay: Replay::new(),
            created: now,
            initiator: false,
        });
        self.last_sent = now;
        Ok(Received::Reply(RESPONSE_LEN))
    }

    /// The initiator's side of a response (§5.4.4): the session's keys.
    fn on_response<'d>(&mut self, now: u64, message: &mut [u8]) -> Result<Received<'d>, WgError> {
        let receiver = u32_at(message, 8);
        let Some(initiation) = self.initiation.as_ref().filter(|i| i.local_index == receiver) else {
            return Err(WgError::UnknownIndex);
        };
        let sender = u32_at(message, 4);
        let responder_ephemeral: [u8; 32] = message[12..44].try_into().unwrap();
        let mut chaining = kdf1(&initiation.chaining, &responder_ephemeral);
        let mut h = hash(&[&initiation.hash, &responder_ephemeral]);
        let ee = Key::new(
            initiation
                .ephemeral
                .diffie_hellman(&responder_ephemeral)
                .map_err(|_| WgError::Unauthentic)?,
        );
        chaining = kdf1(&chaining, &ee[..]);
        let se = Key::new(
            self.private
                .diffie_hellman(&responder_ephemeral)
                .map_err(|_| WgError::Unauthentic)?,
        );
        chaining = kdf1(&chaining, &se[..]);
        let (c, tau, key) = kdf3(&chaining, &self.psk);
        chaining = c;
        h = hash(&[&h, &tau[..]]);
        let mut empty: [u8; 16] = message[44..60].try_into().unwrap();
        open(&key, &h, &mut empty)?;
        let (send, receive) = kdf2(&chaining, &[]);
        let local_index = initiation.local_index;
        self.initiation = None;
        self.previous = self.current.take();
        self.current = Some(Session {
            local_index,
            remote_index: sender,
            send: ChaCha20Poly1305::new(&send),
            receive: ChaCha20Poly1305::new(&receive),
            send_counter: 0,
            replay: Replay::new(),
            created: now,
            initiator: true,
        });
        self.last_received = Some(now);
        Ok(Received::Nothing)
    }

    /// A cookie reply (§5.4.7), to the initiation this end sent last or to its last response, bound to its MAC1. The
    /// cookie goes on the next handshake message this end sends; an initiation's sent again with it at once.
    fn on_cookie<'d>(&mut self, now: u64, message: &mut [u8]) -> Result<Received<'d>, WgError> {
        let receiver = u32_at(message, 4);
        let initiation = self
            .initiation
            .as_ref()
            .filter(|i| i.local_index == receiver)
            .map(|i| i.mac1);
        let response = self
            .response
            .filter(|(index, _)| *index == receiver)
            .map(|(_, mac1)| mac1);
        let mac1 = initiation.or(response).ok_or(WgError::UnknownIndex)?;
        let nonce: [u8; 24] = message[8..32].try_into().unwrap();
        xaead(&self.cookie_from_peer, &nonce, &mac1, &mut message[32..64], false)?;
        self.cookie = Some((message[32..48].try_into().unwrap(), now));
        if initiation.is_some()
            && let Some(initiation) = self.initiation.as_mut()
        {
            initiation.resend = true;
        }
        Ok(Received::Nothing)
    }

    /// Whether a cookie from the peer is held, for tests.
    #[cfg(test)]
    fn has_cookie(&self) -> bool {
        self.cookie.is_some()
    }

    fn on_data<'d>(&mut self, now: u64, message: &'d mut [u8]) -> Result<Received<'d>, WgError> {
        let receiver = u32_at(message, 4);
        let counter = u64::from_le_bytes(message[8..16].try_into().unwrap());
        // The responder's new session, the first time the initiator uses it.
        let promote = self.next.as_ref().is_some_and(|next| next.local_index == receiver);
        let session = if promote {
            self.next.as_mut()
        } else {
            [self.current.as_mut(), self.previous.as_mut()]
                .into_iter()
                .flatten()
                .find(|session| session.local_index == receiver)
        }
        .ok_or(WgError::UnknownIndex)?;
        if now.saturating_sub(session.created) >= REJECT_AFTER_TIME {
            return Err(WgError::NoSession);
        }
        if !session.replay.allows(counter) {
            return Err(WgError::Replay);
        }
        let body_length = message.len() - 16 - TAG_LEN;
        let (body, tag) = message[16..].split_at_mut(body_length);
        let tag: &[u8; TAG_LEN] = (&*tag).try_into().unwrap();
        session
            .receive
            .open(&nonce(counter), &[], body, tag)
            .map_err(|_| WgError::Unauthentic)?;
        // Only once it's authentic does it move the window.
        session.replay.take(counter);
        if promote {
            self.previous = self.current.take();
            self.current = self.next.take();
        }
        self.last_received = Some(now);
        let length = message.len() - TAG_LEN;
        Ok(Received::Packet(&message[16..length]))
    }

    /// `packet` as a data message into `out`, padded to 16 bytes: how long the message is. An empty packet is a
    /// keepalive.
    pub fn encrypt(&mut self, now: u64, packet: &[u8], out: &mut [u8]) -> Result<usize, WgError> {
        let session = self
            .current
            .as_mut()
            .filter(|session| now.saturating_sub(session.created) < REJECT_AFTER_TIME)
            .ok_or(WgError::NoSession)?;
        if session.send_counter >= REJECT_AFTER_MESSAGES {
            return Err(WgError::NoSession);
        }
        let padded = packet.len().div_ceil(16) * 16;
        let length = 16 + padded + TAG_LEN;
        if out.len() < length {
            return Err(WgError::TooSmall);
        }
        out[..16].fill(0);
        out[0] = MESSAGE_DATA;
        out[4..8].copy_from_slice(&session.remote_index.to_le_bytes());
        out[8..16].copy_from_slice(&session.send_counter.to_le_bytes());
        out[16..16 + packet.len()].copy_from_slice(packet);
        out[16 + packet.len()..16 + padded].fill(0);
        let tag = session
            .send
            .seal(&nonce(session.send_counter), &[], &mut out[16..16 + padded]);
        out[16 + padded..length].copy_from_slice(&tag);
        session.send_counter += 1;
        self.last_sent = now;
        Ok(length)
    }

    /// What the timers want done at `now` (§6).
    pub fn tick(&mut self, now: u64) -> Action {
        for slot in [&mut self.current, &mut self.previous, &mut self.next] {
            if slot
                .as_ref()
                .is_some_and(|s| now.saturating_sub(s.created) >= REJECT_AFTER_TIME)
            {
                *slot = None;
            }
        }
        if let Some(initiation) = &self.initiation {
            if now.saturating_sub(initiation.started) >= REKEY_ATTEMPT_TIME {
                // Given up on.
                self.initiation = None;
            } else if now.saturating_sub(initiation.sent) >= REKEY_TIMEOUT || initiation.resend {
                return Action::Initiate;
            }
            return Action::Nothing;
        }
        if let Some(session) = &self.current
            && session.initiator
            && (now.saturating_sub(session.created) >= REKEY_AFTER_TIME || session.send_counter >= REKEY_AFTER_MESSAGES)
        {
            return Action::Initiate;
        }
        if self.current.is_some()
            && let Some(received) = self.last_received
            && received > self.last_sent
            && now.saturating_sub(received) >= KEEPALIVE_TIMEOUT
        {
            return Action::Keepalive;
        }
        Action::Nothing
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.psk.zeroize();
        self.static_shared.zeroize();
        self.cookie_secret.zeroize();
    }
}
