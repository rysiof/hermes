//! TLS 1.3 (RFC 8446), client and server, with nothing to do with sockets: bytes from the network go in,
//! bytes for it come out, and application data goes both ways in between. `hermes::net::tls` puts a TCP
//! stream on each side of it.
//!
//! What it does, and nothing more:
//!
//! - TLS 1.3 only. A server that would only do 1.2 is refused with `protocol_version`.
//! - TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256. Not TLS_AES_256_GCM_SHA384.
//! - X25519 for key exchange, and nothing else, so a server that asks for another group by a
//!   HelloRetryRequest is refused, and so is a client that offers no X25519 key.
//! - The server's certificate chain checked by `x509` against trust anchors built into the image, and
//!   its CertificateVerify, by Ed25519 or ECDSA P-256 with SHA-256. No RSA.
//! - No resumption, PSK or 0-RTT: session tickets are read and dropped. No client certificates: if a
//!   server asks, the client says it has none. No ALPN, OCSP or other extensions.
//! - KeyUpdate in both directions, and close_notify.
//!
//! A server here has one Ed25519 key and its chain, and sends no tickets.
//!
//! Every failure sends the alert RFC 8446 says, if there's room, and the connection is finished.

mod client;
mod codec;
pub mod schedule;
mod server;

#[cfg(test)]
mod rfc8448;
#[cfg(test)]
mod tests;

use crate::ed25519;
use crate::hash::Sha256;
use crate::x509::{self, PublicKey, SignatureAlgorithm, Trust, X509Error};
use crate::x25519::SecretKey;
use codec::{Decode, Full, Reader, Writer};
use schedule::{RecordKeys, Secret};
use zeroize::Zeroize;

/// The most plaintext a record can carry.
pub const MAX_FRAGMENT: usize = 1 << 14;
/// What a record adds to that at most: its header, the inner content type, padding and the tag.
pub const RECORD_OVERHEAD: usize = 5 + 256;
/// Enough to hold any record a peer may send.
pub const MAX_RECORD: usize = MAX_FRAGMENT + RECORD_OVERHEAD;
/// What sealing adds to what's sent: a header, a content type and a tag.
const SEAL_OVERHEAD: usize = 5 + 1 + 16;

const CONTENT_CHANGE_CIPHER_SPEC: u8 = 20;
const CONTENT_ALERT: u8 = 21;
const CONTENT_HANDSHAKE: u8 = 22;
const CONTENT_APPLICATION_DATA: u8 = 23;

const CLIENT_HELLO: u8 = 1;
const SERVER_HELLO: u8 = 2;
const NEW_SESSION_TICKET: u8 = 4;
const ENCRYPTED_EXTENSIONS: u8 = 8;
const CERTIFICATE: u8 = 11;
const CERTIFICATE_REQUEST: u8 = 13;
const CERTIFICATE_VERIFY: u8 = 15;
const FINISHED: u8 = 20;
const KEY_UPDATE: u8 = 24;

const EXTENSION_SERVER_NAME: u16 = 0;
const EXTENSION_SUPPORTED_GROUPS: u16 = 10;
const EXTENSION_SIGNATURE_ALGORITHMS: u16 = 13;
const EXTENSION_SUPPORTED_VERSIONS: u16 = 43;
const EXTENSION_KEY_SHARE: u16 = 51;

const TLS13: u16 = 0x0304;
const LEGACY_VERSION: u16 = 0x0303;
const GROUP_X25519: u16 = 0x001d;

/// A ServerHello with this random is a HelloRetryRequest: SHA-256 of "HelloRetryRequest".
const HELLO_RETRY_REQUEST: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11,
    0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CipherSuite {
    Aes128GcmSha256,
    ChaCha20Poly1305Sha256,
}

impl CipherSuite {
    pub const fn code(self) -> u16 {
        match self {
            CipherSuite::Aes128GcmSha256 => 0x1301,
            CipherSuite::ChaCha20Poly1305Sha256 => 0x1303,
        }
    }

    fn from_code(code: u16) -> Option<Self> {
        [CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256]
            .into_iter()
            .find(|suite| suite.code() == code)
    }
}

/// What a CertificateVerify can be signed with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignatureScheme {
    Ed25519,
    EcdsaP256Sha256,
}

impl SignatureScheme {
    pub const fn code(self) -> u16 {
        match self {
            SignatureScheme::Ed25519 => 0x0807,
            SignatureScheme::EcdsaP256Sha256 => 0x0403,
        }
    }

    fn algorithm(self) -> SignatureAlgorithm {
        match self {
            SignatureScheme::Ed25519 => SignatureAlgorithm::Ed25519,
            SignatureScheme::EcdsaP256Sha256 => SignatureAlgorithm::EcdsaSha256,
        }
    }
}

/// An alert, RFC 8446 §6.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alert {
    CloseNotify,
    UnexpectedMessage,
    BadRecordMac,
    RecordOverflow,
    HandshakeFailure,
    BadCertificate,
    UnsupportedCertificate,
    CertificateExpired,
    IllegalParameter,
    UnknownCa,
    DecodeError,
    DecryptError,
    ProtocolVersion,
    InternalError,
    MissingExtension,
    UnsupportedExtension,
    Other(u8),
}

impl Alert {
    pub const fn code(self) -> u8 {
        match self {
            Alert::CloseNotify => 0,
            Alert::UnexpectedMessage => 10,
            Alert::BadRecordMac => 20,
            Alert::RecordOverflow => 22,
            Alert::HandshakeFailure => 40,
            Alert::BadCertificate => 42,
            Alert::UnsupportedCertificate => 43,
            Alert::CertificateExpired => 45,
            Alert::IllegalParameter => 47,
            Alert::UnknownCa => 48,
            Alert::DecodeError => 50,
            Alert::DecryptError => 51,
            Alert::ProtocolVersion => 70,
            Alert::InternalError => 80,
            Alert::MissingExtension => 109,
            Alert::UnsupportedExtension => 110,
            Alert::Other(code) => code,
        }
    }

    fn from_code(code: u8) -> Self {
        [
            Alert::CloseNotify,
            Alert::UnexpectedMessage,
            Alert::BadRecordMac,
            Alert::RecordOverflow,
            Alert::HandshakeFailure,
            Alert::BadCertificate,
            Alert::UnsupportedCertificate,
            Alert::CertificateExpired,
            Alert::IllegalParameter,
            Alert::UnknownCa,
            Alert::DecodeError,
            Alert::DecryptError,
            Alert::ProtocolVersion,
            Alert::InternalError,
            Alert::MissingExtension,
            Alert::UnsupportedExtension,
        ]
        .into_iter()
        .find(|alert| alert.code() == code)
        .unwrap_or(Alert::Other(code))
    }
}

/// Why a connection failed. Once it has, every call says the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TlsError {
    /// Something the peer did was wrong, and it was sent this alert.
    Sent(Alert),
    /// The peer sent this alert.
    Received(Alert),
    /// The server's certificate isn't trusted, and it was told so.
    Certificate(X509Error),
    /// A handshake message bigger than the buffer this connection has for them.
    TooBig,
    /// It's been closed, from this end.
    Closed,
}

impl From<Decode> for TlsError {
    fn from(_: Decode) -> Self {
        Self::Sent(Alert::DecodeError)
    }
}

impl From<Full> for TlsError {
    fn from(_: Full) -> Self {
        Self::TooBig
    }
}

/// What a client trusts, and whom it's talking to.
#[derive(Clone, Copy, Debug)]
pub struct ClientConfig<'a> {
    /// The name the certificate has to be for, which also goes in server_name if it's a DNS name.
    pub server_name: &'a str,
    pub trust: Trust<'a>,
    /// In order of preference.
    pub cipher_suites: &'a [CipherSuite],
    /// What the server may sign its CertificateVerify with.
    pub signature_schemes: &'a [SignatureScheme],
}

/// Both suites, AES first.
pub const DEFAULT_SUITES: &[CipherSuite] = &[CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256];
/// Both signatures.
pub const DEFAULT_SCHEMES: &[SignatureScheme] = &[SignatureScheme::Ed25519, SignatureScheme::EcdsaP256Sha256];

impl<'a> ClientConfig<'a> {
    /// For `server_name`, trusting `anchors`, with every suite and signature there is, and no time to
    /// check validity against: see `at`.
    pub const fn new(server_name: &'a str, anchors: &'a [&'a [u8]]) -> Self {
        Self {
            server_name,
            trust: Trust { anchors, now: None },
            cipher_suites: DEFAULT_SUITES,
            signature_schemes: DEFAULT_SCHEMES,
        }
    }

    /// The same, checking certificates' validity at `now`, in seconds since 1970.
    pub const fn at(mut self, now: i64) -> Self {
        self.trust.now = Some(now);
        self
    }
}

/// What a server has to show.
#[derive(Clone, Copy, Debug)]
pub struct ServerConfig<'a> {
    /// DER, the leaf first, then whatever a client needs to reach its anchor.
    pub certificate_chain: &'a [&'a [u8]],
    /// The leaf's key.
    pub key: &'a ed25519::SigningKey,
    /// In order of preference.
    pub cipher_suites: &'a [CipherSuite],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    ClientWaitServerHello,
    ClientWaitEncryptedExtensions,
    ClientWaitCertificate,
    ClientWaitCertificateVerify,
    ClientWaitFinished,
    ServerWaitClientHello,
    ServerWaitFinished,
    Connected,
    Failed(TlsError),
}

#[derive(Clone, Copy)]
enum Role<'a> {
    Client(ClientConfig<'a>),
    Server(ServerConfig<'a>),
}

/// A peer's key, copied out of its certificate.
#[derive(Clone, Copy)]
enum PeerKey {
    Ed25519([u8; 32]),
    P256([u8; 65], usize),
}

impl PeerKey {
    fn of(key: PublicKey<'_>) -> Self {
        match key {
            PublicKey::Ed25519(key) => PeerKey::Ed25519(key),
            PublicKey::P256(point) => {
                let mut out = [0; 65];
                out[..point.len()].copy_from_slice(point);
                PeerKey::P256(out, point.len())
            }
        }
    }

    fn public_key(&self) -> PublicKey<'_> {
        match self {
            PeerKey::Ed25519(key) => PublicKey::Ed25519(*key),
            PeerKey::P256(point, length) => PublicKey::P256(&point[..*length]),
        }
    }
}

/// The secrets of one handshake, wiped when it's over.
#[derive(Default)]
struct Secrets {
    master: Secret,
    client_handshake: Secret,
    server_handshake: Secret,
    client_application: Secret,
    server_application: Secret,
}

impl Drop for Secrets {
    fn drop(&mut self) {
        self.master.zeroize();
        self.client_handshake.zeroize();
        self.server_handshake.zeroize();
        self.client_application.zeroize();
        self.server_application.zeroize();
    }
}

/// Everything but the buffers, so that a message in one can be worked on while another's written to.
struct Core<'a> {
    role: Role<'a>,
    state: State,
    random: [u8; 32],
    key_share: SecretKey,
    session_id: [u8; 32],
    session_id_length: usize,
    suite: CipherSuite,
    transcript: Sha256,
    secrets: Secrets,
    read: Option<RecordKeys>,
    write: Option<RecordKeys>,
    peer_key: Option<PeerKey>,
    certificate_requested: Option<([u8; 255], usize)>,
    peer_closed: bool,
    /// Whether this end has sent close_notify, or a fatal alert.
    closed: bool,
    /// For tests of the other end: a Finished that's wrong, though sealed as it should be.
    #[cfg(test)]
    wrong_finished: bool,
}

/// Bytes waiting to go to the network, as whole records.
struct Out<'b> {
    buffer: &'b mut [u8],
    length: &'b mut usize,
}

impl Out<'_> {
    /// A record of `content`, sealed if there are keys, with what `body` writes in it.
    fn record(
        &mut self,
        keys: Option<&mut RecordKeys>,
        content: u8,
        transcript: Option<&mut Sha256>,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        let start = *self.length;
        let mut writer = Writer::new(self.buffer, start + 5);
        body(&mut writer)?;
        let mut end = writer.position();
        if let Some(transcript) = transcript {
            transcript.update(&self.buffer[start + 5..end]);
        }
        let outer = match keys {
            Some(keys) => {
                let tag_at = end + 1;
                if tag_at + 16 > self.buffer.len() {
                    return Err(TlsError::TooBig);
                }
                self.buffer[end] = content;
                let length = tag_at + 16 - start - 5;
                let header = record_header(CONTENT_APPLICATION_DATA, length);
                let tag = keys.seal(&header, &mut self.buffer[start + 5..tag_at]);
                self.buffer[tag_at..tag_at + 16].copy_from_slice(&tag);
                end = tag_at + 16;
                header
            }
            None => record_header(content, end - start - 5),
        };
        if end - start - 5 > MAX_FRAGMENT + 256 {
            return Err(TlsError::TooBig);
        }
        self.buffer[start..start + 5].copy_from_slice(&outer);
        *self.length = end;
        Ok(())
    }

    /// A handshake message of `kind`, in a record of its own, and in the transcript.
    fn handshake(
        &mut self,
        keys: Option<&mut RecordKeys>,
        transcript: &mut Sha256,
        kind: u8,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        self.record(keys, CONTENT_HANDSHAKE, Some(transcript), |writer| {
            writer.u8(kind)?;
            writer.vector(3, body)
        })
    }
}

fn record_header(content: u8, length: usize) -> [u8; 5] {
    let [high, low] = (length as u16).to_be_bytes();
    [content, 3, 3, high, low]
}

/// The memory a connection works in, which can be anywhere: arrays, a heap, or statics.
pub struct Buffers<B> {
    /// What's come in. `MAX_RECORD` takes any record a peer may send.
    pub rx: B,
    /// What's to go out: a few records of what's written, and a server's whole first flight.
    pub tx: B,
    /// A handshake message in pieces: as much as the biggest certificate chain to be met, and some.
    pub hs: B,
}

/// A TLS connection, as either end. With `SERVER` false it can only be a client, and a server's half of the
/// handshake isn't in the image, as nothing can reach it.
pub struct Connection<'a, B, const SERVER: bool = true> {
    core: Core<'a>,
    rx: B,
    /// What's in `rx`: records from `rx_start` to `rx_end`, and before them, plaintext from `plain.0` to
    /// `plain.1` that's still to be read.
    rx_start: usize,
    rx_end: usize,
    plain: (usize, usize),
    tx: B,
    tx_length: usize,
    hs: B,
    hs_length: usize,
}

/// The content of a CertificateVerify's signature (RFC 8446 §4.4.3).
fn verify_content(context: &[u8; 33], transcript: &[u8; 32]) -> [u8; 130] {
    let mut out = [0x20; 130];
    out[64..97].copy_from_slice(context);
    out[97] = 0;
    out[98..].copy_from_slice(transcript);
    out
}

const SERVER_CONTEXT: &[u8; 33] = b"TLS 1.3, server CertificateVerify";

/// What goes in server_name: a DNS name, never an address.
fn dns_name(name: &str) -> Option<&[u8]> {
    let name = name.strip_suffix('.').unwrap_or(name);
    (!name.is_empty() && name.parse::<core::net::IpAddr>().is_err()).then_some(name.as_bytes())
}

fn extension(writer: &mut Writer, kind: u16, body: impl FnOnce(&mut Writer) -> Result<(), Full>) -> Result<(), Full> {
    writer.u16(kind)?;
    writer.vector(2, body)
}

/// Each of a list of extensions, refusing any type twice, as RFC 8446 §4.2 does.
fn extensions<'d>(
    data: &'d [u8],
    mut each: impl FnMut(u16, Reader<'d>) -> Result<(), TlsError>,
) -> Result<(), TlsError> {
    let mut list = Reader::new(data);
    let mut seen = [0u16; 32];
    let mut count = 0;
    while !list.is_empty() {
        let kind = list.u16()?;
        let body = list.vec16()?;
        if seen[..count].contains(&kind) {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        if count == seen.len() {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        seen[count] = kind;
        count += 1;
        each(kind, Reader::new(body))?;
    }
    Ok(())
}

impl<'a> Core<'a> {
    fn new(role: Role<'a>, random: [u8; 64], state: State) -> Self {
        let mut hello = [0; 32];
        hello.copy_from_slice(&random[..32]);
        let mut key = [0; 32];
        key.copy_from_slice(&random[32..]);
        Self {
            role,
            state,
            random: hello,
            key_share: SecretKey::from_bytes(key),
            session_id: [0; 32],
            session_id_length: 0,
            suite: CipherSuite::Aes128GcmSha256,
            transcript: Sha256::new(),
            secrets: Secrets::default(),
            read: None,
            write: None,
            peer_key: None,
            certificate_requested: None,
            peer_closed: false,
            closed: false,
            #[cfg(test)]
            wrong_finished: false,
        }
    }

    /// From what (EC)DHE agreed and the transcript up to the ServerHello: the handshake traffic secrets.
    fn handshake_secrets(&mut self, shared: &[u8; 32]) {
        let hash = self.transcript.peek();
        let handshake = schedule::handshake_secret(shared);
        self.secrets.client_handshake = schedule::derive_secret(&handshake, b"c hs traffic", &hash);
        self.secrets.server_handshake = schedule::derive_secret(&handshake, b"s hs traffic", &hash);
        self.secrets.master = schedule::master_secret(&handshake);
    }

    /// From the transcript up to the server's Finished: the application traffic secrets.
    fn application_secrets(&mut self) {
        let hash = self.transcript.peek();
        self.secrets.client_application = schedule::derive_secret(&self.secrets.master, b"c ap traffic", &hash);
        self.secrets.server_application = schedule::derive_secret(&self.secrets.master, b"s ap traffic", &hash);
        self.secrets.master.zeroize();
    }

    fn is_client(&self) -> bool {
        matches!(self.role, Role::Client(_))
    }

    /// A handshake message, whole, with its header. Says whether the keys it's read with have changed,
    /// as nothing more may follow it in the same record then.
    fn on_message<const SERVER: bool>(&mut self, message: &[u8], out: &mut Out<'_>) -> Result<bool, TlsError> {
        let kind = message[0];
        let body = &message[4..];
        match (self.state, kind) {
            (State::ClientWaitServerHello, SERVER_HELLO) => self.client_server_hello(message, body),
            (State::ClientWaitEncryptedExtensions, ENCRYPTED_EXTENSIONS) => {
                self.client_encrypted_extensions(message, body)
            }
            (State::ClientWaitCertificate, CERTIFICATE_REQUEST) if self.certificate_requested.is_none() => {
                self.client_certificate_request(message, body)
            }
            (State::ClientWaitCertificate, CERTIFICATE) => self.client_certificate(message, body),
            (State::ClientWaitCertificateVerify, CERTIFICATE_VERIFY) => self.client_certificate_verify(message, body),
            (State::ClientWaitFinished, FINISHED) => self.client_finished(message, body, out),
            (State::ServerWaitClientHello, CLIENT_HELLO) if SERVER => self.server_client_hello(message, body, out),
            (State::ServerWaitFinished, FINISHED) if SERVER => self.server_finished(message, body),
            // Tickets are only for resumption, which isn't done here.
            (State::Connected, NEW_SESSION_TICKET) if self.is_client() => Ok(false),
            (State::Connected, KEY_UPDATE) => self.key_update(body, out),
            _ => Err(TlsError::Sent(Alert::UnexpectedMessage)),
        }
    }

    /// What this end's Finished says: what it should, unless a test wants it wrong.
    fn finished(&self, traffic: &Secret) -> [u8; 32] {
        #[allow(unused_mut)]
        let mut finished = schedule::finished(traffic, &self.transcript.peek());
        #[cfg(test)]
        if self.wrong_finished {
            finished[0] ^= 1;
        }
        finished
    }

    /// The traffic secrets this end reads and writes with now, once connected.
    fn traffic_secrets(&mut self) -> (&mut Secret, &mut Secret) {
        let secrets = &mut self.secrets;
        if matches!(self.role, Role::Client(_)) {
            (&mut secrets.server_application, &mut secrets.client_application)
        } else {
            (&mut secrets.client_application, &mut secrets.server_application)
        }
    }

    fn key_update(&mut self, body: &[u8], out: &mut Out<'_>) -> Result<bool, TlsError> {
        let mut reader = Reader::new(body);
        let requested = reader.u8()?;
        reader.finish()?;
        if requested > 1 {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let suite = self.suite;
        let (read, _) = self.traffic_secrets();
        *read = schedule::next_traffic_secret(read);
        let keys = RecordKeys::new(suite, read);
        self.read = Some(keys);
        if requested == 1 {
            self.send_key_update(false, out)?;
        }
        Ok(true)
    }

    fn send_key_update(&mut self, ask_peer: bool, out: &mut Out<'_>) -> Result<(), TlsError> {
        // A KeyUpdate isn't part of the handshake's transcript, so this one goes in a throwaway.
        let mut unused = Sha256::new();
        out.handshake(self.write.as_mut(), &mut unused, KEY_UPDATE, |writer| {
            writer.u8(ask_peer.into())
        })?;
        let suite = self.suite;
        let (_, write) = self.traffic_secrets();
        *write = schedule::next_traffic_secret(write);
        let keys = RecordKeys::new(suite, write);
        self.write = Some(keys);
        Ok(())
    }
}

impl<'a, B: AsRef<[u8]> + AsMut<[u8]>> Connection<'a, B, true> {
    /// A server, waiting for a ClientHello. `random` is as for a client.
    pub fn server(config: ServerConfig<'a>, random: [u8; 64], buffers: Buffers<B>) -> Self {
        Self::new(
            Core::new(Role::Server(config), random, State::ServerWaitClientHello),
            buffers,
        )
    }
}

impl<'a, B: AsRef<[u8]> + AsMut<[u8]>, const SERVER: bool> Connection<'a, B, SERVER> {
    fn new(core: Core<'a>, buffers: Buffers<B>) -> Self {
        Self {
            core,
            rx: buffers.rx,
            rx_start: 0,
            rx_end: 0,
            plain: (0, 0),
            tx: buffers.tx,
            tx_length: 0,
            hs: buffers.hs,
            hs_length: 0,
        }
    }

    /// A client, with its ClientHello waiting to go. `random` has to come from a CSPRNG: it's the hello's
    /// random and the X25519 key.
    pub fn client(config: ClientConfig<'a>, random: [u8; 64], buffers: Buffers<B>) -> Result<Self, TlsError> {
        let mut connection = Self::new(
            Core::new(Role::Client(config), random, State::ClientWaitServerHello),
            buffers,
        );
        let core = &mut connection.core;
        let mut out = Out {
            buffer: connection.tx.as_mut(),
            length: &mut connection.tx_length,
        };
        core.send_client_hello(&config, &mut out)?;
        Ok(connection)
    }

    pub fn is_handshaking(&self) -> bool {
        !matches!(self.core.state, State::Connected | State::Failed(_))
    }

    pub fn is_connected(&self) -> bool {
        self.core.state == State::Connected
    }

    /// Whether the peer has sent close_notify: there'll be nothing more to read.
    pub fn is_peer_closed(&self) -> bool {
        self.core.peer_closed
    }

    pub fn error(&self) -> Option<TlsError> {
        match self.core.state {
            State::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// The suite agreed on, once there is one.
    pub fn suite(&self) -> Option<CipherSuite> {
        (!matches!(
            self.core.state,
            State::ClientWaitServerHello | State::ServerWaitClientHello
        ))
        .then_some(self.core.suite)
    }

    /// What's waiting to go to the network.
    pub fn outgoing(&self) -> &[u8] {
        &self.tx.as_ref()[..self.tx_length]
    }

    /// That `count` bytes of `outgoing` went.
    pub fn sent(&mut self, count: usize) {
        let count = count.min(self.tx_length);
        self.tx.as_mut().copy_within(count..self.tx_length, 0);
        self.tx_length -= count;
    }

    /// Where bytes from the network go, then to be told of with `received`. Empty if there's no room until
    /// something's read.
    pub fn incoming(&mut self) -> &mut [u8] {
        let keep = if self.plain.0 < self.plain.1 {
            self.plain.0
        } else {
            self.rx_start
        };
        if keep > 0 {
            self.rx.as_mut().copy_within(keep..self.rx_end, 0);
            self.plain = (self.plain.0.saturating_sub(keep), self.plain.1.saturating_sub(keep));
            self.rx_start -= keep;
            self.rx_end -= keep;
        }
        let end = self.rx_end;
        &mut self.rx.as_mut()[end..]
    }

    /// That `count` bytes were put in `incoming`, which are then worked on as far as they go.
    pub fn received(&mut self, count: usize) -> Result<(), TlsError> {
        self.rx_end = (self.rx_end + count).min(self.rx.as_ref().len());
        self.process()
    }

    /// Takes as much of `data` as there's room for, works on it, and says how much it took.
    pub fn receive(&mut self, data: &[u8]) -> Result<usize, TlsError> {
        let room = self.incoming();
        let count = room.len().min(data.len());
        room[..count].copy_from_slice(&data[..count]);
        self.received(count)?;
        Ok(count)
    }

    /// Application data that's come in, as much as fits. Zero if there's none yet, or if the peer's closed.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, TlsError> {
        if let State::Failed(error) = self.core.state {
            return Err(error);
        }
        let (start, end) = self.plain;
        let count = out.len().min(end - start);
        out[..count].copy_from_slice(&self.rx.as_ref()[start..start + count]);
        self.plain.0 += count;
        if self.plain.0 == self.plain.1 {
            self.plain = (0, 0);
            self.process()?;
        }
        Ok(count)
    }

    /// How much application data there is to read.
    pub fn readable(&self) -> usize {
        self.plain.1 - self.plain.0
    }

    /// Seals as much of `data` as there's room for in one record, and says how much that was: none
    /// until there's room again in `outgoing`.
    pub fn write(&mut self, data: &[u8]) -> Result<usize, TlsError> {
        match self.core.state {
            State::Failed(error) => return Err(error),
            State::Connected if !self.core.closed => {}
            _ => return Err(TlsError::Closed),
        }
        let room = self.tx.as_ref().len().saturating_sub(self.tx_length + SEAL_OVERHEAD);
        let count = room.min(MAX_FRAGMENT).min(data.len());
        if count == 0 {
            return Ok(0);
        }
        let mut out = Out {
            buffer: self.tx.as_mut(),
            length: &mut self.tx_length,
        };
        out.record(self.core.write.as_mut(), CONTENT_APPLICATION_DATA, None, |writer| {
            writer.bytes(&data[..count])
        })?;
        Ok(count)
    }

    /// Moves this end's keys on, and if `ask_peer`, asks the peer to do the same with its own.
    pub fn update_keys(&mut self, ask_peer: bool) -> Result<(), TlsError> {
        if self.core.state != State::Connected || self.core.closed {
            return Err(self.error().unwrap_or(TlsError::Closed));
        }
        let mut out = Out {
            buffer: self.tx.as_mut(),
            length: &mut self.tx_length,
        };
        self.core.send_key_update(ask_peer, &mut out)
    }

    /// Sends close_notify. Whatever the peer sends after can still be read.
    pub fn close(&mut self) {
        if !self.core.closed {
            self.alert(Alert::CloseNotify);
        }
    }

    /// Sends `alert`, sealed if there are keys, if there's room, and marks this end closed.
    fn alert(&mut self, alert: Alert) {
        self.core.closed = true;
        let level = if alert == Alert::CloseNotify { 1 } else { 2 };
        let mut out = Out {
            buffer: self.tx.as_mut(),
            length: &mut self.tx_length,
        };
        let _ = out.record(self.core.write.as_mut(), CONTENT_ALERT, None, |writer| {
            writer.u8(level)?;
            writer.u8(alert.code())
        });
    }

    fn fail(&mut self, error: TlsError) -> TlsError {
        if let State::Failed(first) = self.core.state {
            return first;
        }
        let alert = match error {
            TlsError::Sent(alert) => Some(alert),
            TlsError::Certificate(why) => Some(match why {
                X509Error::Unsupported | X509Error::UnknownCritical | X509Error::BadUsage => {
                    Alert::UnsupportedCertificate
                }
                X509Error::Expired | X509Error::NotYetValid => Alert::CertificateExpired,
                X509Error::UnknownIssuer => Alert::UnknownCa,
                _ => Alert::BadCertificate,
            }),
            TlsError::TooBig => Some(Alert::InternalError),
            TlsError::Received(_) | TlsError::Closed => None,
        };
        if let Some(alert) = alert
            && !self.core.closed
        {
            self.alert(alert);
        }
        self.core.closed = true;
        self.core.state = State::Failed(error);
        self.plain = (0, 0);
        error
    }

    /// Works through whole records, until there's application data to read or no whole record left.
    fn process(&mut self) -> Result<(), TlsError> {
        if let State::Failed(error) = self.core.state {
            return Err(error);
        }
        while self.plain.0 == self.plain.1 && !self.core.peer_closed {
            match self.next_record() {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => return Err(self.fail(error)),
            }
        }
        Ok(())
    }

    /// One record, if there's a whole one. Says whether there was.
    fn next_record(&mut self) -> Result<bool, TlsError> {
        let start = self.rx_start;
        let available = self.rx_end - start;
        if available < 5 {
            return Ok(false);
        }
        let header: [u8; 5] = self.rx.as_ref()[start..start + 5].try_into().expect("five bytes");
        let content = header[0];
        let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
        if length > MAX_FRAGMENT + 256 {
            return Err(TlsError::Sent(Alert::RecordOverflow));
        }
        if available < 5 + length {
            if 5 + length > self.rx.as_ref().len() {
                return Err(TlsError::TooBig);
            }
            return Ok(false);
        }
        let body = start + 5..start + 5 + length;
        self.rx_start = body.end;
        let encrypted = self.core.read.is_some();
        match content {
            CONTENT_CHANGE_CIPHER_SPEC => {
                // Only for middleboxes, from a peer in compatibility mode, during the handshake.
                if !self.is_handshaking() || self.rx.as_ref()[body] != [1] {
                    return Err(TlsError::Sent(Alert::UnexpectedMessage));
                }
                Ok(true)
            }
            CONTENT_APPLICATION_DATA if encrypted => {
                if length < 17 {
                    return Err(TlsError::Sent(Alert::BadRecordMac));
                }
                let tag_at = body.end - 16;
                let tag: [u8; 16] = self.rx.as_ref()[tag_at..body.end].try_into().expect("16 bytes");
                let keys = self.core.read.as_mut().expect("encrypted");
                keys.open(&header, &mut self.rx.as_mut()[body.start..tag_at], &tag)
                    .map_err(|_| TlsError::Sent(Alert::BadRecordMac))?;
                let inner = &self.rx.as_ref()[body.start..tag_at];
                let Some(type_at) = inner.iter().rposition(|byte| *byte != 0) else {
                    return Err(TlsError::Sent(Alert::UnexpectedMessage));
                };
                if type_at > MAX_FRAGMENT {
                    return Err(TlsError::Sent(Alert::RecordOverflow));
                }
                let inner_content = inner[type_at];
                self.inner(inner_content, body.start..body.start + type_at)?;
                Ok(true)
            }
            // A peer that fails before it has keys can only say so in the clear, and it's worth hearing why.
            CONTENT_HANDSHAKE | CONTENT_ALERT if !encrypted || (content == CONTENT_ALERT && self.is_handshaking()) => {
                if length > MAX_FRAGMENT {
                    return Err(TlsError::Sent(Alert::RecordOverflow));
                }
                self.inner(content, body)?;
                Ok(true)
            }
            _ => Err(TlsError::Sent(Alert::UnexpectedMessage)),
        }
    }

    /// What a record held, once opened: its content type and where it is in `rx`.
    fn inner(&mut self, content: u8, range: core::ops::Range<usize>) -> Result<(), TlsError> {
        match content {
            CONTENT_HANDSHAKE => {
                if range.is_empty() {
                    return Err(TlsError::Sent(Alert::UnexpectedMessage));
                }
                let end = self.hs_length + range.len();
                if end > self.hs.as_ref().len() {
                    return Err(TlsError::TooBig);
                }
                let (rx, hs) = (self.rx.as_ref(), self.hs.as_mut());
                hs[self.hs_length..end].copy_from_slice(&rx[range]);
                self.hs_length = end;
                self.messages()
            }
            CONTENT_ALERT => {
                let alert = &self.rx.as_ref()[range];
                let [_, code] = alert else {
                    return Err(TlsError::Sent(Alert::DecodeError));
                };
                match Alert::from_code(*code) {
                    Alert::CloseNotify => {
                        self.core.peer_closed = true;
                        Ok(())
                    }
                    // user_canceled, which is followed by close_notify.
                    Alert::Other(90) => Ok(()),
                    alert => Err(TlsError::Received(alert)),
                }
            }
            CONTENT_APPLICATION_DATA => {
                if self.core.state != State::Connected || self.hs_length != 0 {
                    return Err(TlsError::Sent(Alert::UnexpectedMessage));
                }
                if !range.is_empty() {
                    self.plain = (range.start, range.end);
                }
                Ok(())
            }
            _ => Err(TlsError::Sent(Alert::UnexpectedMessage)),
        }
    }

    /// Each whole handshake message in `hs`.
    fn messages(&mut self) -> Result<(), TlsError> {
        while self.hs_length >= 4 {
            let hs = self.hs.as_ref();
            let length = usize::from(hs[1]) << 16 | usize::from(hs[2]) << 8 | usize::from(hs[3]);
            if 4 + length > hs.len() {
                return Err(TlsError::TooBig);
            }
            if self.hs_length < 4 + length {
                break;
            }
            let mut out = Out {
                buffer: self.tx.as_mut(),
                length: &mut self.tx_length,
            };
            let keys_changed = self
                .core
                .on_message::<SERVER>(&self.hs.as_ref()[..4 + length], &mut out)?;
            self.hs.as_mut().copy_within(4 + length..self.hs_length, 0);
            self.hs_length -= 4 + length;
            // RFC 8446 §5.1: no message may be split across a change of keys.
            if keys_changed && self.hs_length != 0 {
                return Err(TlsError::Sent(Alert::UnexpectedMessage));
            }
        }
        Ok(())
    }
}
