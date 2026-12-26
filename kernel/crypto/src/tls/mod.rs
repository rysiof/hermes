//! TLS 1.3 (RFC 8446) and TLS 1.2 (RFC 5246), client and server, with nothing to do with sockets: bytes from
//! the network go in, bytes for it come out, and application data goes both ways in between.
//! `hermes::net::tls` puts a TCP stream on each side of it. DTLS 1.2 is `dtls`, on TLS 1.2's handshake.
//!
//! What it does, and nothing more:
//!
//! - Which version is the suites': a client offering suites of both says so, and takes what the server
//!   picks, checking 1.3's downgrade sentinel if it offered 1.3 and got 1.2. A server does 1.3 if the
//!   client offers it and they share a 1.3 suite, and 1.2 otherwise, if it has 1.2 suites.
//! - TLS 1.3: TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256, X25519 and nothing else, so a
//!   server that asks for another group by a HelloRetryRequest is refused, and so is a client that offers
//!   no X25519 key. KeyUpdate in both directions.
//! - TLS 1.2 (`v12`): ECDHE_ECDSA with AES-128-GCM, AES-256-GCM, ChaCha20-Poly1305 and AES-128-CCM-8, over
//!   X25519 or P-256; PSK with AES-128-GCM and AES-128-CCM-8. The extended master secret (RFC 7627) is
//!   required both ways, and renegotiation is refused: renegotiation_info is sent empty and has to come
//!   back empty, and a HelloRequest or a second ClientHello is answered with `no_renegotiation`.
//! - The server's certificate chain checked by `x509` against trust anchors built into the image, and
//!   its signature, by Ed25519 or ECDSA P-256 with SHA-256. No RSA.
//! - No resumption or 0-RTT: session tickets are read and dropped. No client certificates: if a server
//!   asks, the client says it has none. ALPN (RFC 7301) both ways and in both versions; no OCSP or other
//!   extensions.
//! - close_notify.
//!
//! A server here has one key, Ed25519 or P-256, and its chain, or PSKs for TLS 1.2, and sends no tickets.
//!
//! Every failure sends the alert the RFCs say, if there's room, and the connection is finished.

mod client;
mod codec;
pub mod dtls;

pub mod schedule;
mod server;
pub mod v12;

#[cfg(test)]
mod rfc8448;
#[cfg(test)]
mod tests;

use crate::ed25519;
use crate::hash::{Sha256, Sha384};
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
/// What sealing adds to what's sent at most: a header, and TLS 1.3's content type and tag, or TLS 1.2's
/// explicit nonce and tag.
const SEAL_OVERHEAD: usize = 5 + 8 + 16;
/// An alert's record at most, and TLS 1.3's of a KeyUpdate. What's written leaves room for one of each in `tx`, and a
/// KeyUpdate for the alert, so that a peer which takes nothing for a while can still be answered, and be told why it's over.
const ALERT_RECORD: usize = 2 + SEAL_OVERHEAD;
const KEY_UPDATE_RECORD: usize = 5 + 4 + 1 + 1 + 16;

const CONTENT_CHANGE_CIPHER_SPEC: u8 = 20;
const CONTENT_ALERT: u8 = 21;
const CONTENT_HANDSHAKE: u8 = 22;
const CONTENT_APPLICATION_DATA: u8 = 23;

const HELLO_REQUEST: u8 = 0;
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
const EXTENSION_EC_POINT_FORMATS: u16 = 11;
const EXTENSION_SIGNATURE_ALGORITHMS: u16 = 13;
const EXTENSION_ALPN: u16 = 16;
const EXTENSION_EXTENDED_MASTER_SECRET: u16 = 23;
const EXTENSION_SUPPORTED_VERSIONS: u16 = 43;
const EXTENSION_KEY_SHARE: u16 = 51;
const EXTENSION_RENEGOTIATION_INFO: u16 = 0xff01;

const TLS13: u16 = 0x0304;
const LEGACY_VERSION: u16 = 0x0303;
const TLS12: u16 = 0x0303;
const DTLS12: u16 = 0xfefd;
const GROUP_X25519: u16 = 0x001d;
const GROUP_SECP256R1: u16 = 0x0017;

/// A ServerHello with this random is a HelloRetryRequest: SHA-256 of "HelloRetryRequest".
const HELLO_RETRY_REQUEST: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11,
    0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// A cipher suite, of TLS 1.3 or of TLS 1.2. A configuration's list of them also says which versions it
/// speaks, as Zephyr's `TLS_CIPHERSUITE_LIST` does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CipherSuite {
    /// TLS 1.3's TLS_AES_128_GCM_SHA256.
    Aes128GcmSha256,
    /// TLS 1.3's TLS_CHACHA20_POLY1305_SHA256.
    ChaCha20Poly1305Sha256,
    /// TLS 1.2's TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256.
    EcdheEcdsaAes128GcmSha256,
    /// TLS 1.2's TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384.
    EcdheEcdsaAes256GcmSha384,
    /// TLS 1.2's TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256.
    EcdheEcdsaChaCha20Poly1305Sha256,
    /// TLS 1.2's TLS_ECDHE_ECDSA_WITH_AES_128_CCM_8, LwM2M's for certificates.
    EcdheEcdsaAes128Ccm8,
    /// TLS 1.2's TLS_PSK_WITH_AES_128_GCM_SHA256.
    PskAes128GcmSha256,
    /// TLS 1.2's TLS_PSK_WITH_AES_128_CCM_8, LwM2M's for PSKs.
    PskAes128Ccm8,
}

/// How a TLS 1.2 suite agrees on its premaster secret.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyExchange {
    /// Ephemeral X25519 or P-256, signed by the server's certificate's key.
    EcdheEcdsa,
    /// A pre-shared key and nothing else.
    Psk,
}

impl CipherSuite {
    pub const ALL: [CipherSuite; 8] = [
        CipherSuite::Aes128GcmSha256,
        CipherSuite::ChaCha20Poly1305Sha256,
        CipherSuite::EcdheEcdsaAes128GcmSha256,
        CipherSuite::EcdheEcdsaAes256GcmSha384,
        CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256,
        CipherSuite::EcdheEcdsaAes128Ccm8,
        CipherSuite::PskAes128GcmSha256,
        CipherSuite::PskAes128Ccm8,
    ];

    pub const fn code(self) -> u16 {
        match self {
            CipherSuite::Aes128GcmSha256 => 0x1301,
            CipherSuite::ChaCha20Poly1305Sha256 => 0x1303,
            CipherSuite::EcdheEcdsaAes128GcmSha256 => 0xc02b,
            CipherSuite::EcdheEcdsaAes256GcmSha384 => 0xc02c,
            CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256 => 0xcca9,
            CipherSuite::EcdheEcdsaAes128Ccm8 => 0xc0ae,
            CipherSuite::PskAes128GcmSha256 => 0x00a8,
            CipherSuite::PskAes128Ccm8 => 0xc0a8,
        }
    }

    pub fn from_code(code: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|suite| suite.code() == code)
    }

    /// Whether it's TLS 1.3's.
    pub const fn is_tls13(self) -> bool {
        matches!(self, CipherSuite::Aes128GcmSha256 | CipherSuite::ChaCha20Poly1305Sha256)
    }

    /// For TLS 1.2's suites, how they agree on keys.
    pub const fn key_exchange(self) -> Option<KeyExchange> {
        match self {
            CipherSuite::Aes128GcmSha256 | CipherSuite::ChaCha20Poly1305Sha256 => None,
            CipherSuite::PskAes128GcmSha256 | CipherSuite::PskAes128Ccm8 => Some(KeyExchange::Psk),
            _ => Some(KeyExchange::EcdheEcdsa),
        }
    }

    /// For TLS 1.2's suites, what records are protected with, and the PRF's hash.
    pub const fn tls12(self) -> Option<(v12::record::Bulk, v12::prf::PrfHash)> {
        use v12::prf::PrfHash::{Sha256, Sha384};
        use v12::record::Bulk;
        match self {
            CipherSuite::Aes128GcmSha256 | CipherSuite::ChaCha20Poly1305Sha256 => None,
            CipherSuite::EcdheEcdsaAes128GcmSha256 | CipherSuite::PskAes128GcmSha256 => Some((Bulk::Aes128Gcm, Sha256)),
            CipherSuite::EcdheEcdsaAes256GcmSha384 => Some((Bulk::Aes256Gcm, Sha384)),
            CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256 => Some((Bulk::ChaCha20Poly1305, Sha256)),
            CipherSuite::EcdheEcdsaAes128Ccm8 | CipherSuite::PskAes128Ccm8 => Some((Bulk::Aes128Ccm8, Sha256)),
        }
    }
}

/// Which version a connection agreed on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Version {
    Tls13,
    Tls12,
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
    NoRenegotiation,
    MissingExtension,
    UnsupportedExtension,
    UnknownPskIdentity,
    NoApplicationProtocol,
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
            Alert::NoRenegotiation => 100,
            Alert::MissingExtension => 109,
            Alert::UnsupportedExtension => 110,
            Alert::UnknownPskIdentity => 115,
            Alert::NoApplicationProtocol => 120,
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
            Alert::NoRenegotiation,
            Alert::MissingExtension,
            Alert::UnsupportedExtension,
            Alert::UnknownPskIdentity,
            Alert::NoApplicationProtocol,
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
    /// Asked of a connection whose version hasn't got it, such as a KeyUpdate in TLS 1.2, or a configuration
    /// with nothing to offer.
    Unsupported,
    /// DTLS: the peer never answered, however long it was waited for.
    TimedOut,
}

/// The alert that says what `error` was, if it's one to tell the peer.
fn alert_for(error: TlsError) -> Option<Alert> {
    match error {
        TlsError::Sent(alert) => Some(alert),
        TlsError::Certificate(why) => Some(match why {
            X509Error::Unsupported | X509Error::UnknownCritical | X509Error::BadUsage => Alert::UnsupportedCertificate,
            X509Error::Expired | X509Error::NotYetValid => Alert::CertificateExpired,
            X509Error::UnknownIssuer => Alert::UnknownCa,
            _ => Alert::BadCertificate,
        }),
        TlsError::TooBig => Some(Alert::InternalError),
        TlsError::Received(_) | TlsError::Closed | TlsError::Unsupported | TlsError::TimedOut => None,
    }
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

/// A pre-shared key and the identity it goes by, for TLS 1.2's PSK suites.
#[derive(Clone, Copy, Debug)]
pub struct Psk<'a> {
    pub identity: &'a [u8],
    pub key: &'a [u8],
}

/// The longest PSK taken, as mbedTLS's default.
pub const MAX_PSK: usize = 64;

/// Whether a client checks the server's certificate: Zephyr's `TLS_PEER_VERIFY`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeerVerify {
    /// The chain is checked against the anchors and the name, and a failure fails the handshake.
    Required,
    /// Nothing about the certificate is checked but that its key signed the handshake: anyone in the
    /// middle can be the server. For tests, and for what's authenticated some other way.
    None,
}

/// What a client trusts, and whom it's talking to.
#[derive(Clone, Copy, Debug)]
pub struct ClientConfig<'a> {
    /// The name the certificate has to be for, which also goes in server_name if it's a DNS name.
    pub server_name: &'a str,
    pub trust: Trust<'a>,
    /// In order of preference, of either version or both.
    pub cipher_suites: &'a [CipherSuite],
    /// What the server may sign with.
    pub signature_schemes: &'a [SignatureScheme],
    /// For TLS 1.2's PSK suites, which are only offered if there's one.
    pub psk: Option<Psk<'a>>,
    pub peer_verify: PeerVerify,
    /// The application protocols offered by ALPN (RFC 7301), in order of preference, such as `b"h2"`.
    /// Empty offers none.
    pub alpn: &'a [&'a [u8]],
}

/// TLS 1.3's suites, AES first.
pub const DEFAULT_SUITES: &[CipherSuite] = &[CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256];
/// TLS 1.2's suites with certificates, AES-128-GCM first.
pub const TLS12_SUITES: &[CipherSuite] = &[
    CipherSuite::EcdheEcdsaAes128GcmSha256,
    CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256,
    CipherSuite::EcdheEcdsaAes256GcmSha384,
    CipherSuite::EcdheEcdsaAes128Ccm8,
];
/// TLS 1.2's PSK suites, CCM-8 first, as LwM2M wants.
pub const PSK_SUITES: &[CipherSuite] = &[CipherSuite::PskAes128Ccm8, CipherSuite::PskAes128GcmSha256];
/// Both versions, 1.3 first.
pub const BOTH_VERSIONS: &[CipherSuite] = &[
    CipherSuite::Aes128GcmSha256,
    CipherSuite::ChaCha20Poly1305Sha256,
    CipherSuite::EcdheEcdsaAes128GcmSha256,
    CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256,
    CipherSuite::EcdheEcdsaAes256GcmSha384,
    CipherSuite::EcdheEcdsaAes128Ccm8,
];
/// Both signatures.
pub const DEFAULT_SCHEMES: &[SignatureScheme] = &[SignatureScheme::Ed25519, SignatureScheme::EcdsaP256Sha256];

impl<'a> ClientConfig<'a> {
    /// For `server_name`, trusting `anchors`, with TLS 1.3's suites and every signature there is, and no
    /// time to check validity against: see `at`.
    pub const fn new(server_name: &'a str, anchors: &'a [&'a [u8]]) -> Self {
        Self {
            server_name,
            trust: Trust { anchors, now: None },
            cipher_suites: DEFAULT_SUITES,
            signature_schemes: DEFAULT_SCHEMES,
            psk: None,
            peer_verify: PeerVerify::Required,
            alpn: &[],
        }
    }

    /// The same, checking certificates' validity at `now`, in seconds since 1970.
    pub const fn at(mut self, now: i64) -> Self {
        self.trust.now = Some(now);
        self
    }

    /// The suites it would offer: TLS 1.2's PSK suites only with a PSK, and in DTLS, TLS 1.2's alone.
    fn offers(&self, dtls: bool) -> impl Iterator<Item = CipherSuite> + '_ {
        let psk = self.psk.is_some();
        self.cipher_suites
            .iter()
            .copied()
            .filter(move |suite| match suite.key_exchange() {
                None => !dtls,
                Some(KeyExchange::Psk) => psk,
                Some(KeyExchange::EcdheEcdsa) => true,
            })
    }

    fn offers_where(&self, dtls: bool, which: impl Fn(CipherSuite) -> bool) -> bool {
        self.offers(dtls).any(which)
    }
}

/// The key a server signs with.
#[derive(Clone, Copy, Debug)]
pub enum ServerKey<'a> {
    Ed25519(&'a ed25519::SigningKey),
    P256(&'a crate::p256::SigningKey),
}

impl ServerKey<'_> {
    fn scheme(self) -> SignatureScheme {
        match self {
            ServerKey::Ed25519(_) => SignatureScheme::Ed25519,
            ServerKey::P256(_) => SignatureScheme::EcdsaP256Sha256,
        }
    }

    /// Signs `message` into `out`, which is enough for either: ECDSA's in DER, as TLS has it.
    fn sign(self, message: &[u8], out: &mut [u8; 72]) -> usize {
        match self {
            ServerKey::Ed25519(key) => {
                out[..64].copy_from_slice(&key.sign(message));
                64
            }
            ServerKey::P256(key) => ecdsa_der(&key.sign_sha256(message), out),
        }
    }
}

/// An ECDSA signature as DER: a SEQUENCE of two INTEGERs, each as short as it can be and positive.
fn ecdsa_der(fixed: &[u8; 64], out: &mut [u8; 72]) -> usize {
    let mut at = 2;
    for half in fixed.chunks(32) {
        let skip = half.iter().position(|byte| *byte != 0).unwrap_or(31);
        let value = &half[skip..];
        let pad = usize::from(value[0] & 0x80 != 0);
        out[at] = 0x02;
        out[at + 1] = (value.len() + pad) as u8;
        out[at + 2] = 0;
        out[at + 2 + pad..at + 2 + pad + value.len()].copy_from_slice(value);
        at += 2 + pad + value.len();
    }
    out[0] = 0x30;
    out[1] = (at - 2) as u8;
    at
}

/// What a server has to show.
#[derive(Clone, Copy, Debug)]
pub struct ServerConfig<'a> {
    /// DER, the leaf first, then whatever a client needs to reach its anchor. Empty for PSKs alone.
    pub certificate_chain: &'a [&'a [u8]],
    /// The leaf's key, if there's a chain.
    pub key: Option<ServerKey<'a>>,
    /// In order of preference, of either version or both.
    pub cipher_suites: &'a [CipherSuite],
    /// The PSKs it knows, for TLS 1.2's PSK suites.
    pub psks: &'a [Psk<'a>],
    /// The application protocols it speaks, in its order of preference: the first of these a client
    /// offers by ALPN is chosen, and a client offering only others is refused with
    /// `no_application_protocol`. Empty ignores ALPN.
    pub alpn: &'a [&'a [u8]],
}

/// The hash of the handshake so far, with both hashes a suite might want, as which isn't known until
/// the ServerHello.
#[derive(Clone, Default)]
pub(crate) struct Transcript {
    sha256: Sha256,
    sha384: Sha384,
}

impl Transcript {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        self.sha256.update(data);
        self.sha384.update(data);
    }

    /// SHA-256's, which is all TLS 1.3's suites here use.
    pub(crate) fn peek(&self) -> [u8; 32] {
        self.sha256.peek()
    }

    /// The one `hash` says, into `out`.
    pub(crate) fn peek_with<'o>(&self, hash: v12::prf::PrfHash, out: &'o mut [u8; 48]) -> &'o [u8] {
        match hash {
            v12::prf::PrfHash::Sha256 => out[..32].copy_from_slice(&self.sha256.peek()),
            v12::prf::PrfHash::Sha384 => *out = self.sha384.peek(),
        }
        &out[..hash.output_len()]
    }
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
    /// TLS 1.2's handshake, which `Core::v12` has.
    Tls12,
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
    /// The ephemeral key's bytes, for TLS 1.2's ECDHE, by X25519 or P-256.
    ephemeral: [u8; 32],
    master: Secret,
    client_handshake: Secret,
    server_handshake: Secret,
    client_application: Secret,
    server_application: Secret,
}

impl Drop for Secrets {
    fn drop(&mut self) {
        self.ephemeral.zeroize();
        self.master.zeroize();
        self.client_handshake.zeroize();
        self.server_handshake.zeroize();
        self.client_application.zeroize();
        self.server_application.zeroize();
    }
}

/// One direction's record protection, of TLS 1.3 or 1.2, which never both have keys in one connection.
enum Keys {
    None,
    Tls13(RecordKeys),
    Tls12(v12::Keys),
}

impl Keys {
    fn is_some(&self) -> bool {
        !matches!(self, Keys::None)
    }

    fn tls13(&mut self) -> Option<&mut RecordKeys> {
        match self {
            Keys::Tls13(keys) => Some(keys),
            _ => None,
        }
    }

    fn tls12(&mut self) -> Option<&mut v12::Keys> {
        match self {
            Keys::Tls12(keys) => Some(keys),
            _ => None,
        }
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
    transcript: Transcript,
    secrets: Secrets,
    /// Each direction's keys, of either version.
    read: Keys,
    write: Keys,
    /// TLS 1.2's handshake, once a ServerHello or ClientHello has chosen it.
    v12: Option<v12::Handshake<'a>>,
    peer_key: Option<PeerKey>,
    certificate_requested: Option<([u8; 255], usize)>,
    peer_closed: bool,
    /// Whether this end has sent close_notify, or a fatal alert.
    closed: bool,
    /// The peer's asked for this end's keys to move on, and they haven't since.
    update_owed: bool,
    /// The application protocol ALPN agreed on, in TLS 1.3.
    alpn: Option<&'a [u8]>,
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
        transcript: Option<&mut Transcript>,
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
        transcript: &mut Transcript,
        kind: u8,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        self.record(keys, CONTENT_HANDSHAKE, Some(transcript), |writer| {
            writer.u8(kind)?;
            writer.vector(3, body)
        })
    }
}

impl Out<'_> {
    /// A TLS 1.2 record of `content`, protected if there are keys, with what `body` writes in it.
    fn record12(
        &mut self,
        keys: Option<&mut v12::Keys>,
        content: u8,
        transcript: Option<&mut Transcript>,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        let start = *self.length;
        let bulk = keys.as_ref().map(|keys| keys.protection.bulk());
        let (explicit, tag) = bulk.map_or((0, 0), |bulk| (bulk.explicit_len(), bulk.tag_len()));
        let at = start + 5 + explicit;
        if at > self.buffer.len() {
            return Err(TlsError::TooBig);
        }
        let mut writer = Writer::new(self.buffer, at);
        body(&mut writer)?;
        let plain_end = writer.position();
        let plain = plain_end - at;
        if let Some(transcript) = transcript {
            transcript.update(&self.buffer[at..plain_end]);
        }
        let end = plain_end + tag;
        if end > self.buffer.len() || plain > MAX_FRAGMENT {
            return Err(TlsError::TooBig);
        }
        if let Some(keys) = keys {
            keys.protection
                .seal(keys.sequence, content, TLS12, &mut self.buffer[start + 5..end], plain);
            keys.sequence += 1;
        }
        self.buffer[start..start + 5].copy_from_slice(&record_header(content, end - start - 5));
        *self.length = end;
        Ok(())
    }
}

/// TLS 1.2's handshake, writing to a stream.
struct StreamFlight<'o, 'b> {
    out: &'o mut Out<'b>,
    write: &'o mut Keys,
}

impl v12::Flight for StreamFlight<'_, '_> {
    fn message(
        &mut self,
        transcript: &mut Transcript,
        kind: u8,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError> {
        self.out
            .record12(self.write.tls12(), CONTENT_HANDSHAKE, Some(transcript), |writer| {
                writer.u8(kind)?;
                writer.vector(3, body)
            })
    }

    fn change_cipher_spec(&mut self, keys: v12::record::Protection) -> Result<(), TlsError> {
        self.out
            .record12(self.write.tls12(), CONTENT_CHANGE_CIPHER_SPEC, None, |writer| {
                writer.u8(1)
            })?;
        *self.write = Keys::Tls12(v12::Keys::new(keys));
        Ok(())
    }

    fn warn(&mut self, alert: Alert) -> Result<(), TlsError> {
        // Nobody has to say it, and the alert that ends the connection may want the room.
        if self.out.buffer.len() - *self.out.length < 2 * ALERT_RECORD {
            return Ok(());
        }
        self.out.record12(self.write.tls12(), CONTENT_ALERT, None, |writer| {
            writer.u8(1)?;
            writer.u8(alert.code())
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

/// A ClientHello's body, for whatever `config` offers: TLS 1.3 if it has 1.3's suites and `share` is
/// the X25519 key to offer, TLS 1.2 if it has 1.2's, and DTLS 1.2 alone if there's a `cookie`, empty or not.
fn write_client_hello(
    w: &mut Writer,
    config: &ClientConfig<'_>,
    random: &[u8; 32],
    share: Option<&[u8; 32]>,
    cookie: Option<&[u8]>,
) -> Result<(), Full> {
    let dtls = cookie.is_some();
    let tls13 = share.is_some() && config.offers_where(dtls, CipherSuite::is_tls13);
    let tls12 = config.offers_where(dtls, |suite| !suite.is_tls13());
    let ecdhe = config.offers_where(dtls, |suite| suite.key_exchange() == Some(KeyExchange::EcdheEcdsa));
    w.u16(if dtls { DTLS12 } else { LEGACY_VERSION })?;
    w.bytes(random)?;
    // No session ID, so no middlebox compatibility mode, and nothing to resume.
    w.vector(1, |_| Ok(()))?;
    if let Some(cookie) = cookie {
        w.vector(1, |w| w.bytes(cookie))?;
    }
    w.vector(2, |w| {
        config
            .offers(dtls)
            .filter(|suite| tls13 || !suite.is_tls13())
            .try_for_each(|suite| w.u16(suite.code()))
    })?;
    w.vector(1, |w| w.u8(0))?;
    w.vector(2, |w| {
        if let Some(name) = dns_name(config.server_name) {
            extension(w, EXTENSION_SERVER_NAME, |w| {
                w.vector(2, |w| {
                    w.u8(0)?;
                    w.vector(2, |w| w.bytes(name))
                })
            })?;
        }
        if tls13 || ecdhe {
            extension(w, EXTENSION_SUPPORTED_GROUPS, |w| {
                w.vector(2, |w| {
                    w.u16(GROUP_X25519)?;
                    if ecdhe { w.u16(GROUP_SECP256R1) } else { Ok(()) }
                })
            })?;
            extension(w, EXTENSION_SIGNATURE_ALGORITHMS, |w| {
                w.vector(2, |w| {
                    config
                        .signature_schemes
                        .iter()
                        .try_for_each(|scheme| w.u16(scheme.code()))
                })
            })?;
        }
        if ecdhe {
            // Uncompressed points only, as RFC 8422 has them.
            extension(w, EXTENSION_EC_POINT_FORMATS, |w| w.vector(1, |w| w.u8(0)))?;
        }
        if tls12 {
            extension(w, EXTENSION_EXTENDED_MASTER_SECRET, |_| Ok(()))?;
            // Empty: this is no renegotiation, and there won't be one.
            extension(w, EXTENSION_RENEGOTIATION_INFO, |w| w.vector(1, |_| Ok(())))?;
        }
        if !config.alpn.is_empty() {
            extension(w, EXTENSION_ALPN, |w| write_alpn(w, config.alpn))?;
        }
        if let (true, Some(share)) = (tls13, share) {
            extension(w, EXTENSION_SUPPORTED_VERSIONS, |w| {
                w.vector(1, |w| {
                    w.u16(TLS13)?;
                    if tls12 { w.u16(TLS12) } else { Ok(()) }
                })
            })?;
            extension(w, EXTENSION_KEY_SHARE, |w| {
                w.vector(2, |w| {
                    w.u16(GROUP_X25519)?;
                    w.vector(2, |w| w.bytes(share))
                })
            })?;
        }
        Ok(())
    })
}

/// ALPN's ProtocolNameList: each name a vector of one byte's length, in a vector of two.
fn write_alpn(w: &mut Writer, names: &[&[u8]]) -> Result<(), Full> {
    w.vector(2, |w| names.iter().try_for_each(|name| w.vector(1, |w| w.bytes(name))))
}

/// A server's choice from a client's ALPN list: the first of `ours` it has, or `no_application_protocol`
/// if it has none of them (RFC 7301 §3.2). With nothing of `ours`, ALPN is ignored.
fn choose_alpn<'a>(mut data: Reader<'_>, ours: &[&'a [u8]]) -> Result<Option<&'a [u8]>, TlsError> {
    let list = data.vec16()?;
    data.finish()?;
    let mut names = Reader::new(list);
    let mut offered = [&[][..]; 16];
    let mut count = 0;
    while !names.is_empty() {
        let name = names.vec8()?;
        if name.is_empty() {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        if count < offered.len() {
            offered[count] = name;
            count += 1;
        }
    }
    if count == 0 {
        return Err(TlsError::Sent(Alert::DecodeError));
    }
    if ours.is_empty() {
        return Ok(None);
    }
    ours.iter()
        .copied()
        .find(|name| offered[..count].contains(name))
        .map(Some)
        .ok_or(TlsError::Sent(Alert::NoApplicationProtocol))
}

/// A server's ALPN answer, which has to be one name and one this client offered.
fn check_alpn<'a>(mut data: Reader<'_>, offered: &[&'a [u8]]) -> Result<&'a [u8], TlsError> {
    let mut list = Reader::new(data.vec16()?);
    data.finish()?;
    let name = list.vec8()?;
    list.finish()?;
    offered
        .iter()
        .copied()
        .find(|ours| *ours == name)
        .ok_or(TlsError::Sent(Alert::IllegalParameter))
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
        let secrets = Secrets {
            ephemeral: key,
            master: [0; 32],
            client_handshake: [0; 32],
            server_handshake: [0; 32],
            client_application: [0; 32],
            server_application: [0; 32],
        };
        Self {
            role,
            state,
            random: hello,
            key_share: SecretKey::from_bytes(key),
            session_id: [0; 32],
            session_id_length: 0,
            suite: CipherSuite::Aes128GcmSha256,
            transcript: Transcript::new(),
            secrets,
            read: Keys::None,
            write: Keys::None,
            v12: None,
            peer_key: None,
            certificate_requested: None,
            peer_closed: false,
            closed: false,
            update_owed: false,
            alpn: None,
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
        if let Some(engine) = self.v12.as_mut() {
            let mut flight = StreamFlight {
                out,
                write: &mut self.write,
            };
            engine.on_message::<SERVER>(kind, body, &[message], &mut flight)?;
            if engine.is_connected() {
                self.state = State::Connected;
            }
            return Ok(false);
        }
        match (self.state, kind) {
            (State::ClientWaitServerHello, SERVER_HELLO) => self.client_server_hello(message, body, out),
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
            (State::Connected, KEY_UPDATE) => self.key_update(body),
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

    /// TLS 1.2's handshake, just put in `v12`, takes over with the hello that chose it. Out of line, as its
    /// frame is big and only a 1.2 handshake wants it.
    #[inline(never)]
    fn tls12_takes_over<const SERVER: bool>(
        &mut self,
        kind: u8,
        message: &[u8],
        out: &mut Out<'_>,
    ) -> Result<bool, TlsError> {
        let engine = self.v12.as_mut().expect("just made");
        #[cfg(test)]
        {
            engine.wrong_finished = self.wrong_finished;
        }
        let mut flight = StreamFlight {
            out,
            write: &mut self.write,
        };
        engine.on_message::<SERVER>(kind, &message[4..], &[message], &mut flight)?;
        self.state = State::Tls12;
        Ok(false)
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

    fn key_update(&mut self, body: &[u8]) -> Result<bool, TlsError> {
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
        self.read = Keys::Tls13(keys);
        // One answer does for as many as ask before there's room for it (RFC 8446 §4.6.3).
        self.update_owed |= requested == 1;
        Ok(true)
    }

    fn send_key_update(&mut self, ask_peer: bool, out: &mut Out<'_>) -> Result<(), TlsError> {
        // A KeyUpdate isn't part of the handshake's transcript, so this one goes in a throwaway.
        let mut unused = Transcript::new();
        out.handshake(self.write.tls13(), &mut unused, KEY_UPDATE, |writer| {
            writer.u8(ask_peer.into())
        })?;
        let suite = self.suite;
        let (_, write) = self.traffic_secrets();
        *write = schedule::next_traffic_secret(write);
        let keys = RecordKeys::new(suite, write);
        self.write = Keys::Tls13(keys);
        self.update_owed = false;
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
    /// random and the ephemeral key. A configuration with nothing to offer, such as PSK suites alone and no
    /// PSK, is `Unsupported`.
    pub fn client(config: ClientConfig<'a>, random: [u8; 64], buffers: Buffers<B>) -> Result<Self, TlsError> {
        if config.offers(false).next().is_none() {
            return Err(TlsError::Unsupported);
        }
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
        if let Some(engine) = &self.core.v12 {
            return Some(engine.suite());
        }
        (!matches!(
            self.core.state,
            State::ClientWaitServerHello | State::ServerWaitClientHello
        ))
        .then_some(self.core.suite)
    }

    /// The application protocol ALPN agreed on, once the handshake has got that far: one of the
    /// config's `alpn`, or none if either end offered nothing or the server ignored it.
    pub fn alpn(&self) -> Option<&'a [u8]> {
        match &self.core.v12 {
            Some(engine) => engine.alpn(),
            None => self.core.alpn,
        }
    }

    /// The version agreed on, once there is one.
    pub fn version(&self) -> Option<Version> {
        if self.core.v12.is_some() {
            Some(Version::Tls12)
        } else {
            self.suite().map(|_| Version::Tls13)
        }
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
        self.answer_key_update();
    }

    /// Whether `tx` has room for a KeyUpdate, and for an alert after it.
    fn has_room_for_key_update(&self) -> bool {
        self.tx.as_ref().len() - self.tx_length >= KEY_UPDATE_RECORD + ALERT_RECORD
    }

    /// Moves this end's keys on if the peer's asked for that, once there's room to say so. Application data written until
    /// then has no room either.
    fn answer_key_update(&mut self) {
        let core = &mut self.core;
        if !core.update_owed || core.closed || core.state != State::Connected || !self.has_room_for_key_update() {
            return;
        }
        let mut out = Out {
            buffer: self.tx.as_mut(),
            length: &mut self.tx_length,
        };
        // It has the room, which is all it can want for.
        let _ = self.core.send_key_update(false, &mut out);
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
        let reserved = SEAL_OVERHEAD + KEY_UPDATE_RECORD + ALERT_RECORD;
        let room = self.tx.as_ref().len().saturating_sub(self.tx_length + reserved);
        let count = room.min(MAX_FRAGMENT).min(data.len());
        if count == 0 {
            return Ok(0);
        }
        let mut out = Out {
            buffer: self.tx.as_mut(),
            length: &mut self.tx_length,
        };
        if self.core.v12.is_some() {
            out.record12(self.core.write.tls12(), CONTENT_APPLICATION_DATA, None, |writer| {
                writer.bytes(&data[..count])
            })?;
        } else {
            out.record(self.core.write.tls13(), CONTENT_APPLICATION_DATA, None, |writer| {
                writer.bytes(&data[..count])
            })?;
        }
        Ok(count)
    }

    /// Moves this end's keys on, and if `ask_peer`, asks the peer to do the same with its own. `TooBig` is that `outgoing` has
    /// no room for that until some of it's gone.
    pub fn update_keys(&mut self, ask_peer: bool) -> Result<(), TlsError> {
        if self.core.state != State::Connected || self.core.closed {
            return Err(self.error().unwrap_or(TlsError::Closed));
        }
        if self.core.v12.is_some() {
            return Err(TlsError::Unsupported);
        }
        if !self.has_room_for_key_update() {
            return Err(TlsError::TooBig);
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
        let body = |writer: &mut Writer| {
            writer.u8(level)?;
            writer.u8(alert.code())
        };
        let _ = if self.core.v12.is_some() {
            out.record12(self.core.write.tls12(), CONTENT_ALERT, None, body)
        } else {
            out.record(self.core.write.tls13(), CONTENT_ALERT, None, body)
        };
    }

    fn fail(&mut self, error: TlsError) -> TlsError {
        if let State::Failed(first) = self.core.state {
            return first;
        }
        if let Some(alert) = alert_for(error)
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
        self.answer_key_update();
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
        if self.core.v12.is_some() {
            return self.next_record12(header, body);
        }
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
                let keys = self.core.read.tls13().expect("encrypted");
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

    /// A TLS 1.2 record, once a hello has chosen 1.2. Out of line, as TLS 1.3 never wants its frame.
    #[inline(never)]
    fn next_record12(&mut self, header: [u8; 5], body: core::ops::Range<usize>) -> Result<bool, TlsError> {
        let content = header[0];
        if header[1..3] != TLS12.to_be_bytes() {
            return Err(TlsError::Sent(Alert::ProtocolVersion));
        }
        if content == CONTENT_CHANGE_CIPHER_SPEC {
            // Keys change here, so no handshake message may be split across it.
            if self.rx.as_ref()[body] != [1] || self.hs_length != 0 || self.core.read.is_some() {
                return Err(TlsError::Sent(Alert::UnexpectedMessage));
            }
            let engine = self.core.v12.as_mut().expect("TLS 1.2");
            let keys = engine.on_change_cipher_spec()?;
            self.core.read = Keys::Tls12(v12::Keys::new(keys));
            return Ok(true);
        }
        let range = match self.core.read.tls12() {
            Some(keys) => {
                let opened = keys
                    .protection
                    .open(keys.sequence, content, TLS12, &mut self.rx.as_mut()[body.clone()])
                    .map_err(|_| TlsError::Sent(Alert::BadRecordMac))?;
                keys.sequence += 1;
                body.start + opened.start..body.start + opened.end
            }
            None if matches!(content, CONTENT_HANDSHAKE | CONTENT_ALERT) => body,
            None => return Err(TlsError::Sent(Alert::UnexpectedMessage)),
        };
        if range.len() > MAX_FRAGMENT {
            return Err(TlsError::Sent(Alert::RecordOverflow));
        }
        match content {
            CONTENT_HANDSHAKE | CONTENT_ALERT | CONTENT_APPLICATION_DATA => self.inner(content, range)?,
            _ => return Err(TlsError::Sent(Alert::UnexpectedMessage)),
        }
        Ok(true)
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
                    // A TLS 1.2 server that wanted to renegotiate, having been told no, carrying on.
                    Alert::NoRenegotiation if alert[0] == 1 => Ok(()),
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
