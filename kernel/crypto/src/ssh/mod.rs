//! An SSH server (RFC 4251 to 4254), with nothing to do with sockets: bytes from the client go in by `receive`, what's
//! for it comes out of `outgoing`, and the application hears of a session's requests and data through a
//! [`Handler`] and answers with `send_data`, `exit_status` and `close_channel`. `hermes::net::ssh` puts a TCP
//! stream and the shell on it.
//!
//! After Zephyr's `subsys/net/lib/ssh`, whose server offers curve25519-sha256, an RSA host key, aes128-ctr with
//! hmac-sha2-256, and password and public-key authentication. Here:
//!
//! - Key exchange by curve25519-sha256 (RFC 8731) and its old name curve25519-sha256@libssh.org, an Ed25519 host
//!   key (ssh-ed25519, RFC 8709), aes128-ctr (RFC 4344) with hmac-sha2-256 (RFC 6668), no compression. OpenSSH's
//!   strict key exchange (kex-strict-s-v00@openssh.com, against Terrapin) when the client offers it: nothing but
//!   the key exchange's messages until the first NEWKEYS, and sequence numbers back to 0 at each.
//! - A packet's length checked before anything else is done with it: at most `MAX_PACKET`, a whole number of
//!   blocks, padding of at least 4; then its MAC, in constant time, before it's decrypted past its first block or
//!   read at all. Any of those wrong ends the connection.
//! - Users by password, compared in constant time, or by Ed25519 public key, its signature checked over the
//!   session's id; `max_auth_tries` failures end the connection. Nothing of the connection protocol (RFC 4254)
//!   is taken before a user has authenticated.
//! - One channel, a session: `pty-req` accepted (and ignored), `shell` and `exec` handed to the handler, each
//!   direction held to the other's window and maximum packet.
//! - No re-keying: a client's second KEXINIT ends the connection, which OpenSSH asks for only after a gigabyte.
//!
//! The ephemeral X25519 key is from the randomness given to `Server::new`; padding is zeros, which aes128-ctr hides.

#[cfg(test)]
mod tests;
mod wire;

use crate::ed25519;
use crate::hash::Sha256;
use crate::hmac::HmacSha256;
use crate::x25519::SecretKey;
use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
pub use wire::{Reader, Short, Writer, names};
use zeroize::Zeroize;

/// What this server says it is (RFC 4253 §4.2), without its CR LF.
pub const VERSION: &[u8] = b"SSH-2.0-Hermes_1.0";
/// The biggest packet taken, as RFC 4253 §6.1 has every implementation take: its length field's value.
pub const MAX_PACKET: usize = 35_000;
const MAC_LEN: usize = 32;
const BLOCK: usize = 16;
/// The block of a packet before there are keys (RFC 4253 §6).
const PLAIN_BLOCK: usize = 8;
/// The longest line before the client's version, and the most of them.
const MAX_LINE: usize = 255;
/// The window this end gives a channel, and the most it takes in one CHANNEL_DATA.
pub const WINDOW: u32 = 64 * 1024;
pub const CHANNEL_MAX_PACKET: u32 = 32 * 1024;

const MSG_DISCONNECT: u8 = 1;
const MSG_IGNORE: u8 = 2;
const MSG_UNIMPLEMENTED: u8 = 3;
const MSG_DEBUG: u8 = 4;
const MSG_SERVICE_REQUEST: u8 = 5;
const MSG_SERVICE_ACCEPT: u8 = 6;
const MSG_KEXINIT: u8 = 20;
const MSG_NEWKEYS: u8 = 21;
const MSG_KEX_ECDH_INIT: u8 = 30;
const MSG_KEX_ECDH_REPLY: u8 = 31;
const MSG_USERAUTH_REQUEST: u8 = 50;
const MSG_USERAUTH_FAILURE: u8 = 51;
const MSG_USERAUTH_SUCCESS: u8 = 52;
const MSG_USERAUTH_PK_OK: u8 = 60;
const MSG_GLOBAL_REQUEST: u8 = 80;
const MSG_REQUEST_FAILURE: u8 = 82;
const MSG_CHANNEL_OPEN: u8 = 90;
const MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const MSG_CHANNEL_OPEN_FAILURE: u8 = 92;
const MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
const MSG_CHANNEL_DATA: u8 = 94;
const MSG_CHANNEL_EXTENDED_DATA: u8 = 95;
const MSG_CHANNEL_EOF: u8 = 96;
const MSG_CHANNEL_CLOSE: u8 = 97;
const MSG_CHANNEL_REQUEST: u8 = 98;
const MSG_CHANNEL_SUCCESS: u8 = 99;
const MSG_CHANNEL_FAILURE: u8 = 100;

/// Why a connection ended (RFC 4253 §11.1).
pub const DISCONNECT_PROTOCOL_ERROR: u32 = 2;
pub const DISCONNECT_KEY_EXCHANGE_FAILED: u32 = 3;
pub const DISCONNECT_MAC_ERROR: u32 = 5;
pub const DISCONNECT_SERVICE_NOT_AVAILABLE: u32 = 7;
pub const DISCONNECT_BY_APPLICATION: u32 = 11;
pub const DISCONNECT_NO_MORE_AUTH_METHODS: u32 = 14;

const KEX: [&[u8]; 2] = [b"curve25519-sha256", b"curve25519-sha256@libssh.org"];
const HOST_KEY: &[u8] = b"ssh-ed25519";
/// What a password's compared against when there's no user, or no password, to compare it with.
const NO_PASSWORD: &[u8] = b"no such user, or no password";
const CIPHER: &[u8] = b"aes128-ctr";
const MAC: &[u8] = b"hmac-sha2-256";
const STRICT_CLIENT: &[u8] = b"kex-strict-c-v00@openssh.com";
const KEXINIT_KEX: &[u8] = b"curve25519-sha256,curve25519-sha256@libssh.org,kex-strict-s-v00@openssh.com";

/// Why the connection's over, or why something can't be done now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SshError {
    /// This end ended it, telling the client why with this reason.
    Disconnected(u32),
    /// The client ended it with this reason.
    PeerDisconnected(u32),
    /// The output's too full: send what's in `outgoing` first.
    Busy,
    /// No channel, or not one that can be sent on now.
    Channel,
}

/// Who may log in, and how.
#[derive(Clone, Copy, Debug)]
pub struct User<'a> {
    pub name: &'a [u8],
    /// None takes no password.
    pub password: Option<&'a [u8]>,
    /// The Ed25519 public keys it may log in with.
    pub keys: &'a [[u8; 32]],
}

#[derive(Clone, Copy, Debug)]
pub struct ServerConfig<'a> {
    pub host_key: &'a ed25519::SigningKey,
    pub users: &'a [User<'a>],
    /// Failed attempts to authenticate before the connection's ended.
    pub max_auth_tries: u32,
}

/// What the application hears of a session.
pub trait Handler {
    /// The client has a terminal, whose keys come raw: the shell has to echo them.
    fn pty(&mut self) {}
    /// The client asks for a shell: whether it gets one.
    fn shell(&mut self) -> bool;
    /// The client asks for `command` to be run: whether it will be.
    fn exec(&mut self, command: &[u8]) -> bool;
    /// What the client typed or sent.
    fn data(&mut self, data: &[u8]);
    /// The client has no more to send.
    fn eof(&mut self) {}
    /// The channel's closed.
    fn closed(&mut self) {}
}

/// The buffers a connection works in: a packet coming in, and what's going out.
pub struct Buffers<B> {
    pub rx: B,
    pub tx: B,
}

/// AES-128 in counter mode and HMAC-SHA-256's key: one direction's protection.
struct Protection {
    aes: Aes128,
    counter: [u8; 16],
    mac_key: [u8; 32],
}

impl Protection {
    fn new(key: &[u8], iv: &[u8], mac_key: &[u8]) -> Self {
        let key: [u8; 16] = key[..16].try_into().unwrap();
        Self {
            aes: Aes128::new(&key.into()),
            counter: iv[..16].try_into().unwrap(),
            mac_key: mac_key[..32].try_into().unwrap(),
        }
    }

    /// Encrypts or decrypts whole blocks.
    fn apply(&mut self, data: &mut [u8]) {
        for block in data.chunks_mut(BLOCK) {
            let mut stream = self.counter.into();
            self.aes.encrypt_block(&mut stream);
            for (byte, key) in block.iter_mut().zip(stream.iter()) {
                *byte ^= key;
            }
            for byte in self.counter.iter_mut().rev() {
                *byte = byte.wrapping_add(1);
                if *byte != 0 {
                    break;
                }
            }
        }
    }

    fn mac(&self, sequence: u32, packet: &[u8]) -> [u8; MAC_LEN] {
        let mut mac = HmacSha256::new(&self.mac_key);
        mac.update(&sequence.to_be_bytes());
        mac.update(packet);
        mac.finish()
    }
}

impl Drop for Protection {
    fn drop(&mut self) {
        self.mac_key.zeroize();
    }
}

/// Where a connection's up to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Before the client's version line.
    Version,
    /// Waiting for its KEXINIT.
    KexInit,
    /// Waiting for its KEX_ECDH_INIT.
    KexEcdh,
    /// Waiting for its NEWKEYS.
    NewKeys,
    /// Waiting for SERVICE_REQUEST ssh-userauth.
    Service,
    /// Waiting for a user to authenticate.
    Auth,
    /// Authenticated: the connection protocol.
    Connected,
    Failed(SshError),
}

/// The session channel.
#[derive(Clone, Copy, Debug)]
struct Channel {
    /// The client's number for it.
    peer: u32,
    /// What this end may still send, and the most at a time.
    peer_window: u32,
    peer_max_packet: u32,
    /// What the client may still send, and what's come since the last WINDOW_ADJUST.
    window: u32,
    consumed: u32,
    close_sent: bool,
}

/// All but the packet coming in, so that a packet can be read while the rest changes.
struct Core<'a, B> {
    config: ServerConfig<'a>,
    state: State,
    tx: B,
    tx_length: usize,
    version: [u8; MAX_LINE],
    version_length: usize,
    kexinit: [u8; 512],
    kexinit_length: usize,
    /// The exchange hash so far: V_C, V_S, I_C and I_S.
    transcript: Sha256,
    ephemeral: SecretKey,
    session_id: Option<[u8; 32]>,
    /// The client's direction's keys, waiting for its NEWKEYS.
    pending_read: Option<Protection>,
    read: Option<Protection>,
    write: Option<Protection>,
    read_sequence: u32,
    write_sequence: u32,
    strict: bool,
    /// A packet the client guessed wrong and sent before the key exchange was agreed, to be ignored.
    skip_guess: bool,
    user: Option<usize>,
    auth_failures: u32,
    channel: Option<Channel>,
}

/// An SSH server of one connection.
pub struct Server<'a, B> {
    rx: B,
    rx_length: usize,
    /// Whether the first block of the packet at the front of `rx` has been decrypted.
    first_block: bool,
    lines: usize,
    core: Core<'a, B>,
}

impl<'a, B: AsRef<[u8]> + AsMut<[u8]>> Server<'a, B> {
    /// A server that's said its version and sent its KEXINIT, with `random` for its ephemeral key and KEXINIT's
    /// cookie.
    pub fn new(config: ServerConfig<'a>, random: [u8; 48], buffers: Buffers<B>) -> Self {
        let mut key = [0; 32];
        key.copy_from_slice(&random[..32]);
        let mut core = Core {
            config,
            state: State::Version,
            tx: buffers.tx,
            tx_length: 0,
            version: [0; MAX_LINE],
            version_length: 0,
            kexinit: [0; 512],
            kexinit_length: 0,
            transcript: Sha256::new(),
            ephemeral: SecretKey::from_bytes(key),
            session_id: None,
            pending_read: None,
            read: None,
            write: None,
            read_sequence: 0,
            write_sequence: 0,
            strict: false,
            skip_guess: false,
            user: None,
            auth_failures: 0,
            channel: None,
        };
        key.zeroize();
        core.push_raw(VERSION);
        core.push_raw(b"\r\n");
        let mut cookie = [0; 16];
        cookie.copy_from_slice(&random[32..]);
        let mut writer = Writer::new(&mut core.kexinit);
        write_kexinit(&mut writer, &cookie).expect("a KEXINIT fits in 512 bytes");
        core.kexinit_length = writer.len();
        let kexinit = core.kexinit;
        let length = core.kexinit_length;
        core.packet(|w| w.bytes(&kexinit[..length]))
            .expect("an empty output takes a KEXINIT");
        Self {
            rx: buffers.rx,
            rx_length: 0,
            first_block: false,
            lines: 0,
            core,
        }
    }

    /// What's waiting to go to the client.
    pub fn outgoing(&self) -> &[u8] {
        &self.core.tx.as_ref()[..self.core.tx_length]
    }

    /// `count` bytes of `outgoing` have gone.
    pub fn sent(&mut self, count: usize) {
        let length = self.core.tx_length;
        self.core.tx.as_mut().copy_within(count..length, 0);
        self.core.tx_length -= count;
    }

    pub fn error(&self) -> Option<SshError> {
        match self.core.state {
            State::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Whether a user's authenticated, and which of the config's.
    pub fn user(&self) -> Option<&'a [u8]> {
        self.core.user.map(|index| self.core.config.users[index].name)
    }

    /// The client's version line.
    pub fn client_version(&self) -> &[u8] {
        &self.core.version[..self.core.version_length]
    }

    pub fn is_strict(&self) -> bool {
        self.core.strict
    }

    /// Whether there's a channel open.
    pub fn has_channel(&self) -> bool {
        self.core.channel.is_some()
    }

    /// Takes in as much of `data` as there's room for, and deals with every whole packet: how much it took.
    pub fn receive(&mut self, data: &[u8], handler: &mut impl Handler) -> Result<usize, SshError> {
        if let State::Failed(error) = self.core.state {
            return Err(error);
        }
        let room = self.rx.as_ref().len() - self.rx_length;
        let count = data.len().min(room);
        self.rx.as_mut()[self.rx_length..self.rx_length + count].copy_from_slice(&data[..count]);
        self.rx_length += count;
        while self.next(handler)? {}
        Ok(count)
    }

    /// Deals with what's at the front of `rx`, if it's whole: whether it was.
    fn next(&mut self, handler: &mut impl Handler) -> Result<bool, SshError> {
        if self.core.state == State::Version {
            return self.version_line();
        }
        // Room for a whole packet's reply is kept, so that nothing has to be held back half done.
        if self.core.room() < 1024 {
            return Ok(false);
        }
        let rx = self.rx.as_mut();
        if self.rx_length < BLOCK {
            return Ok(false);
        }
        if !self.first_block {
            if let Some(read) = self.core.read.as_mut() {
                read.apply(&mut rx[..BLOCK]);
            }
            self.first_block = true;
        }
        let length = u32::from_be_bytes(rx[..4].try_into().unwrap()) as usize;
        // Checked before anything else's done with it (RFC 4253 §6): a peer can't make this end wait for, or take,
        // more than it ever would.
        // Blocks are the cipher's once there's one, and 8 bytes before (§6: the larger of the two).
        let block = if self.core.read.is_some() { BLOCK } else { PLAIN_BLOCK };
        if !(12..=MAX_PACKET).contains(&length)
            || !(4 + length).is_multiple_of(block)
            || 4 + length + MAC_LEN > rx.len()
        {
            return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
        }
        let mac = if self.core.read.is_some() { MAC_LEN } else { 0 };
        let total = 4 + length + mac;
        if self.rx_length < total {
            return Ok(false);
        }
        if let Some(read) = self.core.read.as_mut() {
            // The MAC's of the plaintext, so the rest is decrypted first, and nothing of it is looked at until the
            // MAC's been checked.
            read.apply(&mut rx[BLOCK..4 + length]);
            let expected = read.mac(self.core.read_sequence, &rx[..4 + length]);
            if !crate::ct::eq(&expected, &rx[4 + length..total]) {
                return Err(self.core.disconnect(DISCONNECT_MAC_ERROR));
            }
        }
        let padding = usize::from(rx[4]);
        if padding < 4 || padding + 1 >= length {
            return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
        }
        let sequence = self.core.read_sequence;
        self.core.read_sequence = sequence.wrapping_add(1);
        let result = self.core.on_packet(&rx[5..4 + length - padding], sequence, handler);
        rx.copy_within(total..self.rx_length, 0);
        self.rx_length -= total;
        self.first_block = false;
        result.map(|()| true)
    }

    /// The client's version line, after any lines before it (RFC 4253 §4.2).
    fn version_line(&mut self) -> Result<bool, SshError> {
        let rx = &self.rx.as_ref()[..self.rx_length];
        let Some(end) = rx.iter().position(|byte| *byte == b'\n') else {
            if self.rx_length > MAX_LINE {
                return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
            }
            return Ok(false);
        };
        let line = rx[..end].strip_suffix(b"\r").unwrap_or(&rx[..end]);
        if line.len() > MAX_LINE {
            return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
        }
        let taken = end + 1;
        if line.starts_with(b"SSH-") {
            if !line.starts_with(b"SSH-2.0-") && !line.starts_with(b"SSH-1.99-") {
                return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
            }
            self.core.version[..line.len()].copy_from_slice(line);
            self.core.version_length = line.len();
            self.core.state = State::KexInit;
        } else {
            self.lines += 1;
            if self.lines > 16 {
                return Err(self.core.disconnect(DISCONNECT_PROTOCOL_ERROR));
            }
        }
        self.rx.as_mut().copy_within(taken..self.rx_length, 0);
        self.rx_length -= taken;
        Ok(true)
    }

    /// Sends what of `data` the client's window, its maximum packet and the output let it, as the session's data:
    /// how much went.
    pub fn send_data(&mut self, data: &[u8]) -> Result<usize, SshError> {
        self.core.usable()?;
        let channel = self
            .core
            .channel
            .filter(|channel| !channel.close_sent)
            .ok_or(SshError::Channel)?;
        let room = self.core.room().saturating_sub(64 + MAC_LEN + BLOCK);
        let count = data
            .len()
            .min(channel.peer_window as usize)
            .min(channel.peer_max_packet as usize)
            .min(room);
        if count == 0 {
            return Ok(0);
        }
        self.core.packet(|w| {
            w.u8(MSG_CHANNEL_DATA)?;
            w.u32(channel.peer)?;
            w.string(&data[..count])
        })?;
        self.core.channel.as_mut().unwrap().peer_window -= count as u32;
        Ok(count)
    }

    /// What the client may still be sent on the channel.
    pub fn send_window(&self) -> u32 {
        self.core.channel.map_or(0, |channel| channel.peer_window)
    }

    /// Says how a command ended, then EOF and CLOSE: the end of an `exec`'s, or a shell's, channel.
    pub fn exit_status(&mut self, status: u32) -> Result<(), SshError> {
        self.core.usable()?;
        let channel = self
            .core
            .channel
            .filter(|channel| !channel.close_sent)
            .ok_or(SshError::Channel)?;
        if self.core.room() < 256 {
            return Err(SshError::Busy);
        }
        self.core.packet(|w| {
            w.u8(MSG_CHANNEL_REQUEST)?;
            w.u32(channel.peer)?;
            w.string(b"exit-status")?;
            w.bool(false)?;
            w.u32(status)
        })?;
        self.close_channel()
    }

    /// Sends EOF and CLOSE on the channel.
    pub fn close_channel(&mut self) -> Result<(), SshError> {
        self.core.usable()?;
        let channel = self
            .core
            .channel
            .filter(|channel| !channel.close_sent)
            .ok_or(SshError::Channel)?;
        if self.core.room() < 128 {
            return Err(SshError::Busy);
        }
        self.core.packet(|w| {
            w.u8(MSG_CHANNEL_EOF)?;
            w.u32(channel.peer)
        })?;
        self.core.packet(|w| {
            w.u8(MSG_CHANNEL_CLOSE)?;
            w.u32(channel.peer)
        })?;
        self.core.channel.as_mut().unwrap().close_sent = true;
        Ok(())
    }

    /// Ends the connection with a DISCONNECT of `reason`.
    pub fn disconnect(&mut self, reason: u32) {
        if self.error().is_none() {
            self.core.disconnect(reason);
        }
    }
}

/// This server's KEXINIT's payload: what it does, and nothing else.
fn write_kexinit(w: &mut Writer, cookie: &[u8; 16]) -> Result<(), Short> {
    w.u8(MSG_KEXINIT)?;
    w.bytes(cookie)?;
    w.string(KEXINIT_KEX)?;
    w.string(HOST_KEY)?;
    w.string(CIPHER)?;
    w.string(CIPHER)?;
    w.string(MAC)?;
    w.string(MAC)?;
    w.string(b"none")?;
    w.string(b"none")?;
    w.string(b"")?;
    w.string(b"")?;
    w.bool(false)?;
    w.u32(0)
}

/// Whether a client's name-list has `name`.
fn offers(list: &[u8], name: &[u8]) -> bool {
    names(list).any(|offered| offered == name)
}

/// A key's derivation (RFC 4253 §7.2): HASH(K || H || letter || session_id), of which 32 bytes is enough for any.
fn derive(k: &[u8], h: &[u8; 32], letter: u8, session_id: &[u8; 32]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(k);
    hash.update(h);
    hash.update(&[letter]);
    hash.update(session_id);
    hash.finish()
}

fn short(_: Short) -> SshError {
    SshError::Busy
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> Core<'_, B> {
    fn room(&self) -> usize {
        self.tx.as_ref().len() - self.tx_length
    }

    fn usable(&self) -> Result<(), SshError> {
        match self.state {
            State::Failed(error) => Err(error),
            _ => Ok(()),
        }
    }

    fn push_raw(&mut self, bytes: &[u8]) {
        let end = self.tx_length + bytes.len();
        self.tx.as_mut()[self.tx_length..end].copy_from_slice(bytes);
        self.tx_length = end;
    }

    /// A packet of what `payload` writes, padded, encrypted and MACed if there are keys yet.
    fn packet(&mut self, payload: impl FnOnce(&mut Writer) -> Result<(), Short>) -> Result<(), SshError> {
        let start = self.tx_length;
        let tx = self.tx.as_mut();
        let mut writer = Writer::new(&mut tx[start + 5..]);
        payload(&mut writer).map_err(short)?;
        let payload_length = writer.len();
        // At least 4 of padding, to a whole number of blocks counting the length and padding length (§6).
        let block = if self.write.is_some() { BLOCK } else { PLAIN_BLOCK };
        let mut padding = block - (5 + payload_length) % block;
        if padding < 4 {
            padding += block;
        }
        let length = 1 + payload_length + padding;
        let mac = if self.write.is_some() { MAC_LEN } else { 0 };
        let end = start + 4 + length + mac;
        if end > tx.len() {
            return Err(SshError::Busy);
        }
        tx[start..start + 4].copy_from_slice(&(length as u32).to_be_bytes());
        tx[start + 4] = padding as u8;
        tx[start + 5 + payload_length..start + 4 + length].fill(0);
        if let Some(write) = self.write.as_mut() {
            let tag = write.mac(self.write_sequence, &tx[start..start + 4 + length]);
            write.apply(&mut tx[start..start + 4 + length]);
            tx[start + 4 + length..end].copy_from_slice(&tag);
        }
        self.write_sequence = self.write_sequence.wrapping_add(1);
        self.tx_length = end;
        Ok(())
    }

    /// Ends the connection, telling the client why if there's room.
    fn disconnect(&mut self, reason: u32) -> SshError {
        let _ = self.packet(|w| {
            w.u8(MSG_DISCONNECT)?;
            w.u32(reason)?;
            w.string(b"")?;
            w.string(b"")
        });
        let error = SshError::Disconnected(reason);
        self.state = State::Failed(error);
        error
    }

    fn on_packet(&mut self, payload: &[u8], sequence: u32, handler: &mut impl Handler) -> Result<(), SshError> {
        let Some(&kind) = payload.first() else {
            return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
        };
        if self.skip_guess && self.state == State::KexEcdh {
            self.skip_guess = false;
            return Ok(());
        }
        let kexing = matches!(self.state, State::KexInit | State::KexEcdh | State::NewKeys);
        // In a strict key exchange nothing but its own messages may come before the first NEWKEYS, not even what
        // would otherwise be ignored: that's what lets a man in the middle drop packets unseen (Terrapin).
        if self.strict
            && self.read.is_none()
            && kexing
            && !matches!(kind, MSG_KEXINIT | MSG_KEX_ECDH_INIT | MSG_NEWKEYS)
        {
            return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
        }
        let mut reader = Reader::new(&payload[1..]);
        let result = match kind {
            MSG_DISCONNECT => {
                let reason = reader.u32().unwrap_or(0);
                self.state = State::Failed(SshError::PeerDisconnected(reason));
                return Err(SshError::PeerDisconnected(reason));
            }
            MSG_IGNORE | MSG_DEBUG | MSG_UNIMPLEMENTED => Ok(()),
            MSG_KEXINIT if self.state == State::KexInit => self.on_kexinit(payload, sequence),
            MSG_KEX_ECDH_INIT if self.state == State::KexEcdh => self.on_ecdh_init(reader),
            MSG_NEWKEYS if self.state == State::NewKeys => self.on_newkeys(),
            MSG_SERVICE_REQUEST if self.state == State::Service => self.on_service_request(reader),
            MSG_USERAUTH_REQUEST if self.state == State::Auth => self.on_userauth(reader),
            // The connection protocol, only once a user's authenticated (RFC 4252 §5.3).
            MSG_GLOBAL_REQUEST..=MSG_CHANNEL_FAILURE if self.state != State::Connected => {
                return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
            }
            MSG_GLOBAL_REQUEST => self.on_global_request(reader),
            MSG_CHANNEL_OPEN => self.on_channel_open(reader),
            MSG_CHANNEL_REQUEST => self.on_channel_request(reader, handler),
            MSG_CHANNEL_DATA => self.on_channel_data(reader, handler),
            MSG_CHANNEL_EXTENDED_DATA => Ok(()),
            MSG_CHANNEL_WINDOW_ADJUST => self.on_window_adjust(reader),
            MSG_CHANNEL_EOF => {
                handler.eof();
                Ok(())
            }
            MSG_CHANNEL_CLOSE => self.on_channel_close(handler),
            // A second key exchange: not done here.
            MSG_KEXINIT | MSG_KEX_ECDH_INIT | MSG_NEWKEYS => {
                return Err(self.disconnect(DISCONNECT_KEY_EXCHANGE_FAILED));
            }
            // Out of place, or before what it needs.
            MSG_SERVICE_REQUEST | MSG_USERAUTH_REQUEST => return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR)),
            _ if kexing => return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR)),
            _ => self.packet(|w| {
                w.u8(MSG_UNIMPLEMENTED)?;
                w.u32(sequence)
            }),
        };
        match result {
            // What was in it ended before it should have.
            Err(SshError::Busy) if self.room() >= 1024 => Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR)),
            other => other,
        }
    }

    fn on_kexinit(&mut self, payload: &[u8], sequence: u32) -> Result<(), SshError> {
        let mut reader = Reader::new(&payload[1..]);
        let parsed = (|| -> Result<_, Short> {
            let _cookie = reader.bytes(16)?;
            let kex = reader.string()?;
            let host_key = reader.string()?;
            let ciphers = (reader.string()?, reader.string()?);
            let macs = (reader.string()?, reader.string()?);
            let compression = (reader.string()?, reader.string()?);
            let _languages = (reader.string()?, reader.string()?);
            let follows = reader.bool()?;
            let _reserved = reader.u32()?;
            Ok((kex, host_key, ciphers, macs, compression, follows))
        })();
        let Ok((kex, host_key, ciphers, macs, compression, follows)) = parsed else {
            return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
        };
        // The client's first choice that this end has, for each (RFC 4253 §7.1).
        let chosen_kex = names(kex).find(|name| KEX.contains(name));
        let agreed = chosen_kex.is_some()
            && offers(host_key, HOST_KEY)
            && offers(ciphers.0, CIPHER)
            && offers(ciphers.1, CIPHER)
            && offers(macs.0, MAC)
            && offers(macs.1, MAC)
            && offers(compression.0, b"none")
            && offers(compression.1, b"none");
        if !agreed {
            return Err(self.disconnect(DISCONNECT_KEY_EXCHANGE_FAILED));
        }
        // A guess is right only if it's of what was chosen: else the packet it sent is ignored.
        self.skip_guess = follows && names(kex).next() != chosen_kex;
        if self.session_id.is_none() {
            self.strict = offers(kex, STRICT_CLIENT);
            // OpenSSH's PROTOCOL for strict key exchange: the client's KEXINIT has to be its first packet, which
            // only it says can be known, so anything before it is found out now; and nothing may be ignored before
            // the first NEWKEYS, a wrong guess's packet included.
            if self.strict && (sequence != 0 || self.skip_guess) {
                return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
            }
        }
        let string = |hash: &mut Sha256, bytes: &[u8]| {
            hash.update(&(bytes.len() as u32).to_be_bytes());
            hash.update(bytes);
        };
        let mut transcript = Sha256::new();
        string(&mut transcript, &self.version[..self.version_length]);
        string(&mut transcript, VERSION);
        string(&mut transcript, payload);
        string(&mut transcript, &self.kexinit[..self.kexinit_length]);
        self.transcript = transcript;
        self.state = State::KexEcdh;
        Ok(())
    }

    fn on_ecdh_init(&mut self, mut reader: Reader) -> Result<(), SshError> {
        let client: [u8; 32] = match reader.string().map(<[u8; 32]>::try_from) {
            Ok(Ok(key)) if reader.is_empty() => key,
            _ => return Err(self.disconnect(DISCONNECT_KEY_EXCHANGE_FAILED)),
        };
        let Ok(mut shared) = self.ephemeral.diffie_hellman(&client) else {
            return Err(self.disconnect(DISCONNECT_KEY_EXCHANGE_FAILED));
        };
        let public = self.ephemeral.public_key();
        let host_public = self.config.host_key.public_key();
        let mut blob = [0; 51];
        let mut writer = Writer::new(&mut blob);
        writer
            .string(HOST_KEY)
            .and_then(|()| writer.string(&host_public))
            .unwrap();
        let mut k = [0; 37];
        let k_length = wire::mpint_into(&shared, &mut k);
        shared.zeroize();
        let mut hash = self.transcript.clone();
        for part in [&blob[..], &client, &public] {
            hash.update(&(part.len() as u32).to_be_bytes());
            hash.update(part);
        }
        hash.update(&k[..k_length]);
        let h = hash.finish();
        let session_id = *self.session_id.get_or_insert(h);
        let signature = self.config.host_key.sign(&h);
        self.packet(|w| {
            w.u8(MSG_KEX_ECDH_REPLY)?;
            w.string(&blob)?;
            w.string(&public)?;
            w.u32(4 + HOST_KEY.len() as u32 + 4 + 64)?;
            w.string(HOST_KEY)?;
            w.string(&signature)
        })?;
        self.packet(|w| w.u8(MSG_NEWKEYS))?;
        let key = |letter| derive(&k[..k_length], &h, letter, &session_id);
        let (mut iv_c, mut iv_s, mut key_c, mut key_s, mut mac_c, mut mac_s) =
            (key(b'A'), key(b'B'), key(b'C'), key(b'D'), key(b'E'), key(b'F'));
        k.zeroize();
        self.write = Some(Protection::new(&key_s, &iv_s, &mac_s));
        self.pending_read = Some(Protection::new(&key_c, &iv_c, &mac_c));
        for secret in [&mut iv_c, &mut iv_s, &mut key_c, &mut key_s, &mut mac_c, &mut mac_s] {
            secret.zeroize();
        }
        if self.strict {
            self.write_sequence = 0;
        }
        self.state = State::NewKeys;
        Ok(())
    }

    fn on_newkeys(&mut self) -> Result<(), SshError> {
        self.read = self.pending_read.take();
        if self.strict {
            self.read_sequence = 0;
        }
        self.state = State::Service;
        Ok(())
    }

    fn on_service_request(&mut self, mut reader: Reader) -> Result<(), SshError> {
        if reader.string() != Ok(b"ssh-userauth") {
            return Err(self.disconnect(DISCONNECT_SERVICE_NOT_AVAILABLE));
        }
        self.packet(|w| {
            w.u8(MSG_SERVICE_ACCEPT)?;
            w.string(b"ssh-userauth")
        })?;
        self.state = State::Auth;
        Ok(())
    }

    fn on_userauth(&mut self, mut reader: Reader) -> Result<(), SshError> {
        let user = reader.string().map_err(short)?;
        let service = reader.string().map_err(short)?;
        let method = reader.string().map_err(short)?;
        let index = self.config.users.iter().position(|entry| entry.name == user);
        let mut success = false;
        if service == b"ssh-connection" {
            match method {
                b"password" => {
                    let _change = reader.bool().map_err(short)?;
                    let password = reader.string().map_err(short)?;
                    // A user who isn't there, or has no password, is compared against a dummy all the same, so that
                    // how long it takes doesn't say which users there are; and then fails whatever it was.
                    let wanted = index.and_then(|index| self.config.users[index].password);
                    let matched = crate::ct::eq(wanted.unwrap_or(NO_PASSWORD), password);
                    success = matched & wanted.is_some();
                }
                b"publickey" => {
                    let signed = reader.bool().map_err(short)?;
                    let algorithm = reader.string().map_err(short)?;
                    let blob = reader.string().map_err(short)?;
                    let key = public_key_of(blob).filter(|key| {
                        algorithm == HOST_KEY && index.is_some_and(|index| self.config.users[index].keys.contains(key))
                    });
                    match (key, signed) {
                        (Some(_), false) => {
                            // It may: the client signs next (RFC 4252 §7).
                            return self.packet(|w| {
                                w.u8(MSG_USERAUTH_PK_OK)?;
                                w.string(algorithm)?;
                                w.string(blob)
                            });
                        }
                        (Some(key), true) => {
                            let signature = reader.string().map_err(short)?;
                            success = self.check_signature(&key, user, service, blob, signature);
                        }
                        (None, _) => {}
                    }
                }
                _ => {}
            }
        }
        if success {
            self.user = index;
            self.state = State::Connected;
            return self.packet(|w| w.u8(MSG_USERAUTH_SUCCESS));
        }
        // "none" is how a client asks what there is, and isn't counted.
        if method != b"none" {
            self.auth_failures += 1;
            if self.auth_failures >= self.config.max_auth_tries {
                return Err(self.disconnect(DISCONNECT_NO_MORE_AUTH_METHODS));
            }
        }
        self.packet(|w| {
            w.u8(MSG_USERAUTH_FAILURE)?;
            w.string(b"publickey,password")?;
            w.bool(false)
        })
    }

    /// Whether `signature` is `key`'s over what RFC 4252 §7 has it sign: the session id and the request.
    fn check_signature(&self, key: &[u8; 32], user: &[u8], service: &[u8], blob: &[u8], signature: &[u8]) -> bool {
        let mut signature_reader = Reader::new(signature);
        let (Ok(HOST_KEY), Ok(raw)) = (signature_reader.string(), signature_reader.string()) else {
            return false;
        };
        let Ok(raw) = <&[u8; 64]>::try_from(raw) else {
            return false;
        };
        let session_id = self.session_id.expect("authentication is after the key exchange");
        let mut message = [0u8; 1024];
        let mut writer = Writer::new(&mut message);
        let written = writer
            .string(&session_id)
            .and_then(|()| writer.u8(MSG_USERAUTH_REQUEST))
            .and_then(|()| writer.string(user))
            .and_then(|()| writer.string(service))
            .and_then(|()| writer.string(b"publickey"))
            .and_then(|()| writer.bool(true))
            .and_then(|()| writer.string(HOST_KEY))
            .and_then(|()| writer.string(blob));
        written.is_ok() && ed25519::verify(key, writer.written(), raw).is_ok()
    }

    fn on_global_request(&mut self, mut reader: Reader) -> Result<(), SshError> {
        let _name = reader.string().map_err(short)?;
        if reader.bool().map_err(short)? {
            self.packet(|w| w.u8(MSG_REQUEST_FAILURE))?;
        }
        Ok(())
    }

    fn on_channel_open(&mut self, mut reader: Reader) -> Result<(), SshError> {
        let kind = reader.string().map_err(short)?;
        let peer = reader.u32().map_err(short)?;
        let window = reader.u32().map_err(short)?;
        let max_packet = reader.u32().map_err(short)?;
        if kind != b"session" || self.channel.is_some() {
            // Administratively prohibited, or of an unknown type (RFC 4254 §5.1).
            let reason = if kind == b"session" { 1 } else { 3 };
            return self.packet(|w| {
                w.u8(MSG_CHANNEL_OPEN_FAILURE)?;
                w.u32(peer)?;
                w.u32(reason)?;
                w.string(b"one session at a time")?;
                w.string(b"")
            });
        }
        self.channel = Some(Channel {
            peer,
            peer_window: window,
            peer_max_packet: max_packet,
            window: WINDOW,
            consumed: 0,
            close_sent: false,
        });
        self.packet(|w| {
            w.u8(MSG_CHANNEL_OPEN_CONFIRMATION)?;
            w.u32(peer)?;
            w.u32(0)?;
            w.u32(WINDOW)?;
            w.u32(CHANNEL_MAX_PACKET)
        })
    }

    /// The open channel, if `recipient` is it.
    fn channel_for(&mut self, recipient: u32) -> Result<Channel, SshError> {
        match self.channel {
            Some(channel) if recipient == 0 => Ok(channel),
            _ => Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR)),
        }
    }

    fn on_channel_request(&mut self, mut reader: Reader, handler: &mut impl Handler) -> Result<(), SshError> {
        let recipient = reader.u32().map_err(short)?;
        let channel = self.channel_for(recipient)?;
        let kind = reader.string().map_err(short)?;
        let want_reply = reader.bool().map_err(short)?;
        let granted = match kind {
            // A terminal: the shell does its own echo and line editing, so this needs nothing.
            b"pty-req" => {
                handler.pty();
                true
            }
            b"window-change" => true,
            b"shell" => handler.shell(),
            b"exec" => {
                let command = reader.string().map_err(short)?;
                handler.exec(command)
            }
            _ => false,
        };
        if want_reply {
            self.packet(|w| {
                w.u8(if granted {
                    MSG_CHANNEL_SUCCESS
                } else {
                    MSG_CHANNEL_FAILURE
                })?;
                w.u32(channel.peer)
            })?;
        }
        Ok(())
    }

    fn on_channel_data(&mut self, mut reader: Reader, handler: &mut impl Handler) -> Result<(), SshError> {
        let recipient = reader.u32().map_err(short)?;
        let mut channel = self.channel_for(recipient)?;
        let data = reader.string().map_err(short)?;
        // Past the window this end gave, or bigger than it said it'd take at once.
        if data.len() > channel.window as usize || data.len() > CHANNEL_MAX_PACKET as usize {
            return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
        }
        channel.window -= data.len() as u32;
        channel.consumed += data.len() as u32;
        handler.data(data);
        if channel.consumed >= WINDOW / 2 {
            let increment = channel.consumed;
            channel.window += increment;
            channel.consumed = 0;
            self.packet(|w| {
                w.u8(MSG_CHANNEL_WINDOW_ADJUST)?;
                w.u32(channel.peer)?;
                w.u32(increment)
            })?;
        }
        self.channel = Some(channel);
        Ok(())
    }

    fn on_window_adjust(&mut self, mut reader: Reader) -> Result<(), SshError> {
        let recipient = reader.u32().map_err(short)?;
        let mut channel = self.channel_for(recipient)?;
        let increment = reader.u32().map_err(short)?;
        let Some(window) = channel.peer_window.checked_add(increment) else {
            return Err(self.disconnect(DISCONNECT_PROTOCOL_ERROR));
        };
        channel.peer_window = window;
        self.channel = Some(channel);
        Ok(())
    }

    fn on_channel_close(&mut self, handler: &mut impl Handler) -> Result<(), SshError> {
        if let Some(channel) = self.channel.take()
            && !channel.close_sent
        {
            self.packet(|w| {
                w.u8(MSG_CHANNEL_CLOSE)?;
                w.u32(channel.peer)
            })?;
        }
        handler.closed();
        Ok(())
    }
}

/// The key in an ssh-ed25519 public key blob.
fn public_key_of(blob: &[u8]) -> Option<[u8; 32]> {
    let mut reader = Reader::new(blob);
    if reader.string().ok()? != HOST_KEY {
        return None;
    }
    let key = reader.string().ok()?.try_into().ok()?;
    reader.is_empty().then_some(key)
}
