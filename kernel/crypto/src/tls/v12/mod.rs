//! TLS 1.2's handshake (RFC 5246), both ends, for TLS on a stream and for DTLS 1.2 (RFC 6347), which
//! differ only in how messages are framed and sent: that's a `Flight`'s business, and whole messages
//! come in here with what of them goes in the transcript.
//!
//! - ECDHE_ECDSA (RFC 8422) over X25519 or P-256, the server signing with Ed25519 or ECDSA P-256 and SHA-256,
//!   its certificate checked as TLS 1.3's is; PSK (RFC 4279), with no identity hint.
//! - The extended master secret (RFC 7627), required: a peer that doesn't do it is refused.
//! - renegotiation_info (RFC 5746) sent empty, and refused unless it comes back empty; renegotiation
//!   itself refused, with a `no_renegotiation` warning.
//! - A client that offered TLS 1.3 and gets 1.2 checks the server's random for RFC 8446's downgrade
//!   sentinel, and a server that does 1.3 puts it there when it gives 1.2.
//! - No resumption: a session ID is never offered or given. No client certificates.
//!
//! Nothing the peer sends is taken as application data until its Finished has been checked, in
//! constant time, and Finished covers the whole handshake.

pub mod prf;
pub mod record;

#[cfg(test)]
mod tests;

use super::codec::{Full, Reader, Writer};
use super::{
    Alert, CERTIFICATE, CERTIFICATE_REQUEST, CLIENT_HELLO, CipherSuite, ClientConfig, DTLS12, EXTENSION_ALPN,
    EXTENSION_EC_POINT_FORMATS, EXTENSION_EXTENDED_MASTER_SECRET, EXTENSION_RENEGOTIATION_INFO, EXTENSION_SERVER_NAME,
    EXTENSION_SIGNATURE_ALGORITHMS, EXTENSION_SUPPORTED_GROUPS, FINISHED, GROUP_SECP256R1, GROUP_X25519, HELLO_REQUEST,
    KeyExchange, MAX_PSK, PeerKey, PeerVerify, Psk, Role, SERVER_HELLO, ServerConfig, TLS12, TlsError, Transcript,
    check_alpn, choose_alpn, extension, extensions, write_alpn, write_client_hello,
};
use crate::x509::{self, X509Error};
use crate::x25519::SecretKey;
use prf::{Master, PrfHash};
use record::Protection;
use zeroize::Zeroize;

pub(crate) const HELLO_VERIFY_REQUEST: u8 = 3;
const SERVER_KEY_EXCHANGE: u8 = 12;
const SERVER_HELLO_DONE: u8 = 14;
const CLIENT_KEY_EXCHANGE: u8 = 16;

/// What a TLS 1.3 server puts at the end of its random when it agrees to TLS 1.2.
pub const DOWNGRADE_SENTINEL: [u8; 8] = *b"DOWNGRD\x01";

/// ECParameters' curve_type for a named curve, the only kind there is now.
const NAMED_CURVE: u8 = 3;

/// The longest cookie DTLS 1.2 allows.
pub const MAX_COOKIE: usize = 255;

/// Where a handshake's messages go: records on a stream, or datagrams.
pub(crate) trait Flight {
    /// A handshake message of `kind`, with what `body` writes in it, and into `transcript` as the
    /// framing has it.
    fn message(
        &mut self,
        transcript: &mut Transcript,
        kind: u8,
        body: impl FnOnce(&mut Writer) -> Result<(), Full>,
    ) -> Result<(), TlsError>;

    /// ChangeCipherSpec, after which what's sent is protected with `keys`.
    fn change_cipher_spec(&mut self, keys: Protection) -> Result<(), TlsError>;

    /// A warning alert, which leaves the connection as it was.
    fn warn(&mut self, alert: Alert) -> Result<(), TlsError>;
}

/// One direction's keys, and the next sequence number. TLS's: DTLS keeps its own, with epochs.
pub struct Keys {
    pub protection: Protection,
    pub sequence: u64,
}

impl Keys {
    pub fn new(protection: Protection) -> Self {
        Self {
            protection,
            sequence: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    ClientWaitServerHello,
    ClientWaitCertificate,
    ClientWaitServerKeyExchange,
    ClientWaitServerHelloDone,
    ClientWaitChangeCipherSpec,
    ClientWaitFinished,
    ServerWaitClientHello,
    ServerWaitClientKeyExchange,
    ServerWaitChangeCipherSpec,
    ServerWaitFinished,
    Connected,
}

/// The ECDHE public key the server sent, which the client agrees with.
#[derive(Clone, Copy)]
struct Share {
    group: u16,
    key: [u8; 65],
    length: usize,
}

/// One TLS 1.2 handshake, and once it's done, what's left of it: the suite.
pub struct Handshake<'a> {
    role: Role<'a>,
    state: State,
    dtls: bool,
    client_random: [u8; 32],
    server_random: [u8; 32],
    /// The ephemeral key: X25519's scalar or P-256's, whichever the group is.
    ephemeral: [u8; 32],
    suite: CipherSuite,
    share: Option<Share>,
    transcript: Transcript,
    master: Master,
    peer_key: Option<PeerKey>,
    /// The server's PSK, once the client has said whose.
    psk: Option<Psk<'a>>,
    certificate_requested: bool,
    /// Whether this client offered TLS 1.3, or this server would have given it.
    tls13_too: bool,
    /// The key block, from the ClientKeyExchange until each end's ChangeCipherSpec has taken its keys:
    /// kept as bytes rather than ciphers, which are bigger, as a connection lives on the stack.
    key_block: [u8; KEY_BLOCK],
    /// Which ends' keys are still in it.
    pending_read: bool,
    pending_write: bool,
    /// The application protocol ALPN agreed on.
    alpn: Option<&'a [u8]>,
    /// For tests of the other end: a Finished that's wrong, though sealed as it should be.
    #[cfg(test)]
    pub(crate) wrong_finished: bool,
}

impl Drop for Handshake<'_> {
    fn drop(&mut self) {
        self.ephemeral.zeroize();
        self.master.zeroize();
        self.key_block.zeroize();
    }
}

/// The longest key block: two keys of 32 bytes and two IVs of 12.
const KEY_BLOCK: usize = 2 * (32 + 12);

/// A Finished's verify_data, compared in constant time.
fn check_finished(body: &[u8], expected: &[u8; 12]) -> Result<(), TlsError> {
    if crate::ct::eq(body, expected) {
        Ok(())
    } else {
        Err(TlsError::Sent(Alert::DecryptError))
    }
}

impl<'a> Handshake<'a> {
    fn new(
        role: Role<'a>,
        state: State,
        random: [u8; 32],
        ephemeral: [u8; 32],
        transcript: Transcript,
        dtls: bool,
    ) -> Self {
        let client = matches!(role, Role::Client(_));
        Self {
            role,
            state,
            dtls,
            client_random: if client { random } else { [0; 32] },
            server_random: if client { [0; 32] } else { random },
            ephemeral,
            suite: CipherSuite::EcdheEcdsaAes128GcmSha256,
            share: None,
            transcript,
            master: [0; 48],
            peer_key: None,
            psk: None,
            certificate_requested: false,
            tls13_too: false,
            key_block: [0; KEY_BLOCK],
            pending_read: false,
            pending_write: false,
            alpn: None,
            #[cfg(test)]
            wrong_finished: false,
        }
    }

    /// A client whose ClientHello has gone, in `transcript`, with `random` its random. For TLS, where the
    /// ClientHello offered both versions and the ServerHello said 1.2.
    pub(crate) fn client_after_hello(
        config: ClientConfig<'a>,
        random: [u8; 32],
        ephemeral: [u8; 32],
        transcript: Transcript,
        offered_tls13: bool,
        dtls: bool,
    ) -> Self {
        let mut handshake = Self::new(
            Role::Client(config),
            State::ClientWaitServerHello,
            random,
            ephemeral,
            transcript,
            dtls,
        );
        handshake.tls13_too = offered_tls13;
        handshake
    }

    /// A DTLS client, which sends its first ClientHello now, with no cookie.
    pub(crate) fn dtls_client(
        config: ClientConfig<'a>,
        random: [u8; 32],
        ephemeral: [u8; 32],
        flight: &mut impl Flight,
    ) -> Result<Self, TlsError> {
        let mut handshake = Self::client_after_hello(config, random, ephemeral, Transcript::new(), false, true);
        handshake.send_client_hello(&[], flight)?;
        Ok(handshake)
    }

    /// DTLS's HelloVerifyRequest, which the framing reads: the same ClientHello again, with `cookie`.
    /// Neither the first hello nor the request goes in the transcript (RFC 6347 §4.2.1).
    pub(crate) fn hello_verify_request(&mut self, cookie: &[u8], flight: &mut impl Flight) -> Result<(), TlsError> {
        if self.state != State::ClientWaitServerHello || !self.dtls || cookie.is_empty() || cookie.len() > MAX_COOKIE {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        self.transcript = Transcript::new();
        self.send_client_hello(cookie, flight)
    }

    /// A server, waiting for a ClientHello. `tls13_too` if it does TLS 1.3 as well, which a client that
    /// could have had it then hears of.
    pub(crate) fn server(
        config: ServerConfig<'a>,
        random: [u8; 32],
        ephemeral: [u8; 32],
        tls13_too: bool,
        dtls: bool,
    ) -> Self {
        let mut handshake = Self::new(
            Role::Server(config),
            State::ServerWaitClientHello,
            random,
            ephemeral,
            Transcript::new(),
            dtls,
        );
        handshake.tls13_too = tls13_too;
        handshake
    }

    /// A DTLS server, for a ClientHello whose cookie has been checked.
    pub fn dtls_server(config: ServerConfig<'a>, random: [u8; 32], ephemeral: [u8; 32]) -> Self {
        Self::server(config, random, ephemeral, false, true)
    }

    /// The application protocol ALPN agreed on, once the hellos have said.
    pub fn alpn(&self) -> Option<&'a [u8]> {
        self.alpn
    }

    pub fn suite(&self) -> CipherSuite {
        self.suite
    }

    pub fn is_connected(&self) -> bool {
        self.state == State::Connected
    }

    pub fn is_client(&self) -> bool {
        matches!(self.role, Role::Client(_))
    }

    /// Whether a DTLS client is waiting for its first answer, which may be a HelloVerifyRequest.
    pub fn wants_hello_verify_request(&self) -> bool {
        self.dtls && self.state == State::ClientWaitServerHello
    }

    /// Whether the peer's ChangeCipherSpec is what's next.
    pub fn wants_change_cipher_spec(&self) -> bool {
        matches!(
            self.state,
            State::ClientWaitChangeCipherSpec | State::ServerWaitChangeCipherSpec
        )
    }

    fn version(&self) -> u16 {
        if self.dtls { DTLS12 } else { TLS12 }
    }

    fn prf_hash(&self) -> PrfHash {
        self.suite.tls12().expect("a TLS 1.2 suite").1
    }

    fn transcript_hash<'o>(&self, out: &'o mut [u8; 48]) -> &'o [u8] {
        self.transcript.peek_with(self.prf_hash(), out)
    }

    /// What this end's Finished says, over the transcript so far: what it should, unless a test wants it
    /// wrong.
    fn finished(&self, client: bool) -> [u8; 12] {
        let mut hash = [0; 48];
        #[allow(unused_mut)]
        let mut data = prf::verify_data(self.prf_hash(), &self.master, client, self.transcript_hash(&mut hash));
        #[cfg(test)]
        if self.wrong_finished {
            data[0] ^= 1;
        }
        data
    }

    /// The extended master secret from `premaster` and the transcript so far, then the key block, whose
    /// keys are taken by `keys_of` as each end changes to them.
    fn derive(&mut self, premaster: &mut [u8]) {
        let (bulk, hash) = self.suite.tls12().expect("a TLS 1.2 suite");
        let mut session_hash = [0; 48];
        let session_hash = self.transcript.peek_with(hash, &mut session_hash);
        self.master = prf::extended_master_secret(hash, premaster, session_hash);
        premaster.zeroize();
        let length = 2 * (bulk.key_len() + bulk.iv_len());
        prf::key_block(
            hash,
            &self.master,
            &self.client_random,
            &self.server_random,
            &mut self.key_block[..length],
        );
        self.pending_read = true;
        self.pending_write = true;
    }

    /// The client's keys, or the server's, from the key block: both keys first, then both IVs.
    fn keys_of(&mut self, client: bool) -> Protection {
        let bulk = self.suite.tls12().expect("a TLS 1.2 suite").0;
        let (key, iv) = (bulk.key_len(), bulk.iv_len());
        let (key_at, iv_at) = if client { (0, 2 * key) } else { (key, 2 * key + iv) };
        let keys = Protection::new(
            bulk,
            &self.key_block[key_at..key_at + key],
            &self.key_block[iv_at..iv_at + iv],
        );
        if client == self.is_client() {
            self.pending_write = false;
        } else {
            self.pending_read = false;
        }
        if !self.pending_read && !self.pending_write {
            self.key_block.zeroize();
        }
        keys
    }

    /// This end's keys, for its ChangeCipherSpec.
    fn write_keys(&mut self) -> Result<Protection, TlsError> {
        if !self.pending_write {
            return Err(TlsError::Sent(Alert::InternalError));
        }
        let client = self.is_client();
        Ok(self.keys_of(client))
    }

    /// The peer's ChangeCipherSpec: the keys to read with from now on.
    pub fn on_change_cipher_spec(&mut self) -> Result<Protection, TlsError> {
        let next = match self.state {
            State::ClientWaitChangeCipherSpec => State::ClientWaitFinished,
            State::ServerWaitChangeCipherSpec => State::ServerWaitFinished,
            _ => return Err(TlsError::Sent(Alert::UnexpectedMessage)),
        };
        if !self.pending_read {
            return Err(TlsError::Sent(Alert::UnexpectedMessage));
        }
        let peer_is_client = !self.is_client();
        let keys = self.keys_of(peer_is_client);
        self.state = next;
        Ok(keys)
    }

    /// A whole handshake message: its type, its body, and what of it goes in the transcript.
    // Its frame, with each step's, is only wanted for a TLS 1.2 handshake: not inlined into what TLS 1.3 runs.
    #[inline(never)]
    pub(crate) fn on_message<const SERVER: bool>(
        &mut self,
        kind: u8,
        body: &[u8],
        raw: &[&[u8]],
        flight: &mut impl Flight,
    ) -> Result<(), TlsError> {
        match (self.state, kind) {
            (State::ClientWaitServerHello, SERVER_HELLO) => self.client_server_hello(body, raw),
            (State::ClientWaitCertificate, CERTIFICATE) => self.client_certificate(body, raw),
            (State::ClientWaitServerKeyExchange, SERVER_KEY_EXCHANGE) => self.client_server_key_exchange(body, raw),
            // A PSK server with no identity hint to give sends no ServerKeyExchange at all.
            (State::ClientWaitServerKeyExchange, SERVER_HELLO_DONE)
                if self.suite.key_exchange() == Some(KeyExchange::Psk) =>
            {
                self.client_server_hello_done(body, raw, flight)
            }
            (State::ClientWaitServerHelloDone, CERTIFICATE_REQUEST) if !self.certificate_requested => {
                self.certificate_requested = true;
                raw.iter().for_each(|piece| self.transcript.update(piece));
                Ok(())
            }
            (State::ClientWaitServerHelloDone, SERVER_HELLO_DONE) => self.client_server_hello_done(body, raw, flight),
            (State::ClientWaitFinished, FINISHED) => self.client_finished(body, raw),
            (State::ServerWaitClientHello, CLIENT_HELLO) if SERVER => self.server_client_hello(body, raw, flight),
            (State::ServerWaitClientKeyExchange, CLIENT_KEY_EXCHANGE) if SERVER => {
                self.server_client_key_exchange(body, raw)
            }
            (State::ServerWaitFinished, FINISHED) if SERVER => self.server_finished(body, raw, flight),
            // Renegotiation, asked for by either end, is refused, and the connection carries on as it was.
            (State::Connected, HELLO_REQUEST) if self.is_client() && body.is_empty() => {
                flight.warn(Alert::NoRenegotiation)
            }
            (State::Connected, CLIENT_HELLO) if !self.is_client() && !self.dtls => flight.warn(Alert::NoRenegotiation),
            _ => Err(TlsError::Sent(Alert::UnexpectedMessage)),
        }
    }

    // A client's side.

    fn client_config(&self) -> ClientConfig<'a> {
        match self.role {
            Role::Client(config) => config,
            Role::Server(_) => unreachable!("only a client is in a client's states"),
        }
    }

    fn send_client_hello(&mut self, cookie: &[u8], flight: &mut impl Flight) -> Result<(), TlsError> {
        let config = self.client_config();
        let random = self.client_random;
        flight.message(&mut self.transcript, CLIENT_HELLO, |w| {
            write_client_hello(w, &config, &random, None, Some(cookie))
        })
    }

    fn client_server_hello(&mut self, body: &[u8], raw: &[&[u8]]) -> Result<(), TlsError> {
        let config = self.client_config();
        let mut reader = Reader::new(body);
        if reader.u16()? != self.version() {
            return Err(TlsError::Sent(Alert::ProtocolVersion));
        }
        let random: [u8; 32] = reader.array()?;
        let session_id = reader.vec8()?;
        let code = reader.u16()?;
        let compression = reader.u8()?;
        let list = if reader.is_empty() { &[][..] } else { reader.vec16()? };
        reader.finish()?;
        if session_id.len() > 32 {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        if compression != 0 {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let suite = CipherSuite::from_code(code)
            .filter(|suite| config.offers(self.dtls).any(|offered| offered == *suite) && !suite.is_tls13())
            .ok_or(TlsError::Sent(Alert::IllegalParameter))?;
        let mut extended = false;
        let mut alpn = None;
        extensions(list, |kind, mut data| {
            match kind {
                EXTENSION_ALPN if !config.alpn.is_empty() => {
                    alpn = Some(check_alpn(data, config.alpn)?);
                    return Ok(());
                }
                EXTENSION_RENEGOTIATION_INFO => {
                    // Anything in it would be about a connection being renegotiated, and there's none.
                    if !data.vec8()?.is_empty() {
                        return Err(TlsError::Sent(Alert::HandshakeFailure));
                    }
                }
                EXTENSION_EXTENDED_MASTER_SECRET => extended = true,
                EXTENSION_EC_POINT_FORMATS => {
                    if !data.vec8()?.contains(&0) {
                        return Err(TlsError::Sent(Alert::IllegalParameter));
                    }
                }
                EXTENSION_SERVER_NAME => {}
                _ => return Err(TlsError::Sent(Alert::UnsupportedExtension)),
            }
            Ok(data.finish()?)
        })?;
        // RFC 7627: without it, a man in the middle can have two sessions share a master secret.
        if !extended {
            return Err(TlsError::Sent(Alert::HandshakeFailure));
        }
        // RFC 8446 §4.1.3: a server that does 1.3 says so here when it agrees to 1.2, and a client that
        // offered 1.3 is being downgraded by someone in the middle.
        if self.tls13_too && random[24..] == DOWNGRADE_SENTINEL {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        self.server_random = random;
        self.suite = suite;
        self.alpn = alpn;
        raw.iter().for_each(|piece| self.transcript.update(piece));
        self.state = match suite.key_exchange() {
            Some(KeyExchange::Psk) => State::ClientWaitServerKeyExchange,
            _ => State::ClientWaitCertificate,
        };
        Ok(())
    }

    fn client_certificate(&mut self, body: &[u8], raw: &[&[u8]]) -> Result<(), TlsError> {
        let config = self.client_config();
        let mut reader = Reader::new(body);
        let mut list = Reader::new(reader.vec24()?);
        reader.finish()?;
        let mut chain: [&[u8]; x509::MAX_CHAIN] = [&[]; x509::MAX_CHAIN];
        let mut count = 0;
        while !list.is_empty() {
            let certificate = list.vec24()?;
            if certificate.is_empty() {
                return Err(TlsError::Sent(Alert::DecodeError));
            }
            if count == chain.len() {
                return Err(TlsError::Certificate(X509Error::TooLong));
            }
            chain[count] = certificate;
            count += 1;
        }
        if count == 0 {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        let key = match config.peer_verify {
            PeerVerify::Required => {
                x509::verify_chain(&chain[..count], config.server_name, &config.trust).map_err(TlsError::Certificate)?
            }
            PeerVerify::None => x509::Certificate::parse(chain[0])
                .map_err(TlsError::Certificate)?
                .public_key
                .ok_or(TlsError::Certificate(X509Error::Unsupported))?,
        };
        self.peer_key = Some(PeerKey::of(key));
        raw.iter().for_each(|piece| self.transcript.update(piece));
        self.state = State::ClientWaitServerKeyExchange;
        Ok(())
    }

    fn client_server_key_exchange(&mut self, body: &[u8], raw: &[&[u8]]) -> Result<(), TlsError> {
        let config = self.client_config();
        let mut reader = Reader::new(body);
        if self.suite.key_exchange() == Some(KeyExchange::Psk) {
            // An identity hint, which says nothing this client needs: it has the one PSK.
            let _hint = reader.vec16()?;
            reader.finish()?;
            raw.iter().for_each(|piece| self.transcript.update(piece));
            self.state = State::ClientWaitServerHelloDone;
            return Ok(());
        }
        if reader.u8()? != NAMED_CURVE {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let group = reader.u16()?;
        let public = reader.vec8()?;
        let params = &body[..body.len() - reader.remaining()];
        let code = reader.u16()?;
        let signature = reader.vec16()?;
        reader.finish()?;
        let good = match group {
            GROUP_X25519 => public.len() == 32,
            GROUP_SECP256R1 => public.len() == 65 && public[0] == 4,
            _ => false,
        };
        if !good {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let scheme = config
            .signature_schemes
            .iter()
            .find(|scheme| scheme.code() == code)
            .ok_or(TlsError::Sent(Alert::IllegalParameter))?;
        // What's signed: both randoms, then the parameters, so the server's key vouches for this exchange.
        let mut signed = [0u8; 64 + 4 + 65];
        signed[..32].copy_from_slice(&self.client_random);
        signed[32..64].copy_from_slice(&self.server_random);
        signed[64..64 + params.len()].copy_from_slice(params);
        let key = self.peer_key.as_ref().expect("a certificate came first");
        key.public_key()
            .verify(scheme.algorithm(), &signed[..64 + params.len()], signature)
            .map_err(|_| TlsError::Sent(Alert::DecryptError))?;
        let mut share = Share {
            group,
            key: [0; 65],
            length: public.len(),
        };
        share.key[..public.len()].copy_from_slice(public);
        self.share = Some(share);
        raw.iter().for_each(|piece| self.transcript.update(piece));
        self.state = State::ClientWaitServerHelloDone;
        Ok(())
    }

    /// The server's done: the client's flight, of an empty certificate if one was asked for, its key
    /// exchange, ChangeCipherSpec and Finished.
    fn client_server_hello_done(
        &mut self,
        body: &[u8],
        raw: &[&[u8]],
        flight: &mut impl Flight,
    ) -> Result<(), TlsError> {
        if !body.is_empty() {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        raw.iter().for_each(|piece| self.transcript.update(piece));
        if self.certificate_requested {
            flight.message(&mut self.transcript, CERTIFICATE, |w| w.vector(3, |_| Ok(())))?;
        }
        let mut premaster = [0u8; 4 + 2 * MAX_PSK];
        let length = match self.suite.key_exchange() {
            Some(KeyExchange::Psk) => {
                let psk = self.client_config().psk.ok_or(TlsError::Sent(Alert::InternalError))?;
                flight.message(&mut self.transcript, CLIENT_KEY_EXCHANGE, |w| {
                    w.vector(2, |w| w.bytes(psk.identity))
                })?;
                psk_premaster(psk.key, &mut premaster)?
            }
            _ => {
                let share = self.share.ok_or(TlsError::Sent(Alert::InternalError))?;
                let mut public = [0u8; 65];
                let length = ecdhe(&self.ephemeral, &share, &mut public, &mut premaster)?;
                flight.message(&mut self.transcript, CLIENT_KEY_EXCHANGE, |w| {
                    w.vector(1, |w| w.bytes(&public[..length]))
                })?;
                32
            }
        };
        self.derive(&mut premaster[..length]);
        premaster.zeroize();
        let keys = self.write_keys()?;
        flight.change_cipher_spec(keys)?;
        let finished = self.finished(true);
        flight.message(&mut self.transcript, FINISHED, |w| w.bytes(&finished))?;
        self.state = State::ClientWaitChangeCipherSpec;
        Ok(())
    }

    fn client_finished(&mut self, body: &[u8], raw: &[&[u8]]) -> Result<(), TlsError> {
        let mut hash = [0; 48];
        let expected = prf::verify_data(self.prf_hash(), &self.master, false, self.transcript_hash(&mut hash));
        check_finished(body, &expected)?;
        raw.iter().for_each(|piece| self.transcript.update(piece));
        self.master.zeroize();
        self.ephemeral.zeroize();
        self.state = State::Connected;
        Ok(())
    }

    // A server's side.

    fn server_config(&self) -> ServerConfig<'a> {
        match self.role {
            Role::Server(config) => config,
            Role::Client(_) => unreachable!("only a server is in a server's states"),
        }
    }

    /// The suite this server would rather have of those the client offers, and the group for ECDHE.
    fn choose(
        config: &ServerConfig<'_>,
        offered: &[u8],
        groups: Option<&[u8]>,
        schemes: &[u8],
    ) -> Option<(CipherSuite, u16)> {
        let offers = |code: u16| offered.chunks(2).any(|pair| pair == code.to_be_bytes());
        let has_group = |group: u16| match groups {
            Some(groups) => groups.chunks(2).any(|pair| pair == group.to_be_bytes()),
            // A client that names no curves takes any, and P-256 is the one all have (RFC 8422 §4).
            None => group == GROUP_SECP256R1,
        };
        let group = [GROUP_X25519, GROUP_SECP256R1]
            .into_iter()
            .find(|group| has_group(*group));
        let signable = config.key.is_some_and(|key| {
            !config.certificate_chain.is_empty()
                && schemes.chunks(2).any(|pair| pair == key.scheme().code().to_be_bytes())
        });
        config.cipher_suites.iter().copied().find_map(|suite| {
            if !offers(suite.code()) {
                return None;
            }
            match suite.key_exchange()? {
                KeyExchange::Psk => (!config.psks.is_empty()).then_some((suite, 0)),
                KeyExchange::EcdheEcdsa => signable.then_some(group?).map(|group| (suite, group)),
            }
        })
    }

    fn server_client_hello(&mut self, body: &[u8], raw: &[&[u8]], flight: &mut impl Flight) -> Result<(), TlsError> {
        let config = self.server_config();
        let mut reader = Reader::new(body);
        let version = reader.u16()?;
        let random: [u8; 32] = reader.array()?;
        let session_id = reader.vec8()?;
        if self.dtls {
            let _cookie = reader.vec8()?;
        }
        let suites = reader.vec16()?;
        let compression = reader.vec8()?;
        let list = if reader.is_empty() { &[][..] } else { reader.vec16()? };
        reader.finish()?;
        // DTLS's versions count down: 0xfefd is 1.2, 0xfeff 1.0.
        let too_old = if self.dtls { version > DTLS12 } else { version < TLS12 };
        if too_old {
            return Err(TlsError::Sent(Alert::ProtocolVersion));
        }
        if session_id.len() > 32 || suites.is_empty() || suites.len() % 2 != 0 {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        if !compression.contains(&0) {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        // TLS_EMPTY_RENEGOTIATION_INFO_SCSV says the same as an empty renegotiation_info.
        let (mut extended, mut groups, mut schemes, mut alpn) = (false, None, &[][..], None);
        extensions(list, |kind, mut data| {
            match kind {
                EXTENSION_ALPN => {
                    alpn = choose_alpn(data, config.alpn)?;
                    return Ok(());
                }
                EXTENSION_RENEGOTIATION_INFO => {
                    if !data.vec8()?.is_empty() {
                        return Err(TlsError::Sent(Alert::HandshakeFailure));
                    }
                }
                EXTENSION_EXTENDED_MASTER_SECRET => extended = true,
                EXTENSION_SUPPORTED_GROUPS => groups = Some(data.vec16()?),
                EXTENSION_SIGNATURE_ALGORITHMS => schemes = data.vec16()?,
                // Anything else, the server name included, is what this server is entitled to ignore.
                _ => return Ok(()),
            }
            Ok(data.finish()?)
        })?;
        if !extended {
            return Err(TlsError::Sent(Alert::HandshakeFailure));
        }
        let (suite, group) =
            Self::choose(&config, suites, groups, schemes).ok_or(TlsError::Sent(Alert::HandshakeFailure))?;
        self.client_random = random;
        self.suite = suite;
        self.alpn = alpn;
        if self.tls13_too {
            self.server_random[24..].copy_from_slice(&DOWNGRADE_SENTINEL);
        }
        raw.iter().for_each(|piece| self.transcript.update(piece));

        let (version, server_random) = (self.version(), self.server_random);
        let ecdhe = suite.key_exchange() == Some(KeyExchange::EcdheEcdsa);
        flight.message(&mut self.transcript, SERVER_HELLO, |w| {
            w.u16(version)?;
            w.bytes(&server_random)?;
            w.vector(1, |_| Ok(()))?;
            w.u16(suite.code())?;
            w.u8(0)?;
            w.vector(2, |w| {
                extension(w, EXTENSION_RENEGOTIATION_INFO, |w| w.vector(1, |_| Ok(())))?;
                extension(w, EXTENSION_EXTENDED_MASTER_SECRET, |_| Ok(()))?;
                if ecdhe {
                    extension(w, EXTENSION_EC_POINT_FORMATS, |w| w.vector(1, |w| w.u8(0)))?;
                }
                match alpn {
                    Some(name) => extension(w, EXTENSION_ALPN, |w| write_alpn(w, &[name])),
                    None => Ok(()),
                }
            })
        })?;
        if ecdhe {
            let key = config.key.ok_or(TlsError::Sent(Alert::InternalError))?;
            flight.message(&mut self.transcript, CERTIFICATE, |w| {
                w.vector(3, |w| {
                    config
                        .certificate_chain
                        .iter()
                        .try_for_each(|certificate| w.vector(3, |w| w.bytes(certificate)))
                })
            })?;
            let mut public = [0u8; 65];
            let length = public_share(&self.ephemeral, group, &mut public)?;
            let mut signed = [0u8; 64 + 4 + 65];
            signed[..32].copy_from_slice(&self.client_random);
            signed[32..64].copy_from_slice(&self.server_random);
            signed[64] = NAMED_CURVE;
            signed[65..67].copy_from_slice(&group.to_be_bytes());
            signed[67] = length as u8;
            signed[68..68 + length].copy_from_slice(&public[..length]);
            let params = 4 + length;
            let mut signature = [0; 72];
            let signature_length = key.sign(&signed[..64 + params], &mut signature);
            self.share = Some(Share {
                group,
                key: [0; 65],
                length: 0,
            });
            flight.message(&mut self.transcript, SERVER_KEY_EXCHANGE, |w| {
                w.bytes(&signed[64..64 + params])?;
                w.u16(key.scheme().code())?;
                w.vector(2, |w| w.bytes(&signature[..signature_length]))
            })?;
        }
        flight.message(&mut self.transcript, SERVER_HELLO_DONE, |_| Ok(()))?;
        self.state = State::ServerWaitClientKeyExchange;
        Ok(())
    }

    fn server_client_key_exchange(&mut self, body: &[u8], raw: &[&[u8]]) -> Result<(), TlsError> {
        let config = self.server_config();
        let mut reader = Reader::new(body);
        let mut premaster = [0u8; 4 + 2 * MAX_PSK];
        let length = match self.suite.key_exchange() {
            Some(KeyExchange::Psk) => {
                let identity = reader.vec16()?;
                reader.finish()?;
                // Identities are public; the key found by one is what's secret. An identity this server
                // doesn't know goes on with a key no one has, made from this handshake's own secret, so it
                // fails at the Finished as a wrong key does, and which identities exist can't be asked.
                match config.psks.iter().find(|psk| psk.identity == identity) {
                    Some(psk) => {
                        self.psk = Some(*psk);
                        psk_premaster(psk.key, &mut premaster)?
                    }
                    None => {
                        let mut unknown = crate::hmac::hmac_sha256(&self.ephemeral, b"no such PSK identity");
                        let length = psk_premaster(&unknown[..16], &mut premaster)?;
                        unknown.zeroize();
                        length
                    }
                }
            }
            _ => {
                let public = reader.vec8()?;
                reader.finish()?;
                let group = self.share.ok_or(TlsError::Sent(Alert::InternalError))?.group;
                let mut share = Share {
                    group,
                    key: [0; 65],
                    length: public.len(),
                };
                if public.len() > share.key.len() {
                    return Err(TlsError::Sent(Alert::IllegalParameter));
                }
                share.key[..public.len()].copy_from_slice(public);
                let mut unused = [0u8; 65];
                ecdhe(&self.ephemeral, &share, &mut unused, &mut premaster)?;
                32
            }
        };
        raw.iter().for_each(|piece| self.transcript.update(piece));
        self.derive(&mut premaster[..length]);
        premaster.zeroize();
        self.state = State::ServerWaitChangeCipherSpec;
        Ok(())
    }

    fn server_finished(&mut self, body: &[u8], raw: &[&[u8]], flight: &mut impl Flight) -> Result<(), TlsError> {
        let mut hash = [0; 48];
        let expected = prf::verify_data(self.prf_hash(), &self.master, true, self.transcript_hash(&mut hash));
        check_finished(body, &expected)?;
        raw.iter().for_each(|piece| self.transcript.update(piece));
        let keys = self.write_keys()?;
        flight.change_cipher_spec(keys)?;
        let finished = self.finished(false);
        flight.message(&mut self.transcript, FINISHED, |w| w.bytes(&finished))?;
        self.master.zeroize();
        self.ephemeral.zeroize();
        self.state = State::Connected;
        Ok(())
    }
}

/// RFC 4279 §2's premaster secret for plain PSK: as many zeros as the key is long, then the key, each
/// with its length.
fn psk_premaster(key: &[u8], out: &mut [u8; 4 + 2 * MAX_PSK]) -> Result<usize, TlsError> {
    let n = key.len();
    if n == 0 || n > MAX_PSK {
        return Err(TlsError::Sent(Alert::InternalError));
    }
    out[..2].copy_from_slice(&(n as u16).to_be_bytes());
    out[2..2 + n].fill(0);
    out[2 + n..4 + n].copy_from_slice(&(n as u16).to_be_bytes());
    out[4 + n..4 + 2 * n].copy_from_slice(key);
    Ok(4 + 2 * n)
}

/// This end's public share for `group`, from the ephemeral key, as it's sent: X25519's 32 bytes, or
/// P-256's uncompressed point.
fn public_share(ephemeral: &[u8; 32], group: u16, out: &mut [u8; 65]) -> Result<usize, TlsError> {
    match group {
        GROUP_X25519 => {
            out[..32].copy_from_slice(&SecretKey::from_bytes(*ephemeral).public_key());
            Ok(32)
        }
        GROUP_SECP256R1 => {
            let point = crate::p256::ecdh_public_key(ephemeral).ok_or(TlsError::Sent(Alert::InternalError))?;
            out[0] = 4;
            out[1..].copy_from_slice(&point);
            Ok(65)
        }
        _ => Err(TlsError::Sent(Alert::InternalError)),
    }
}

/// ECDHE with the peer's `share`: this end's public share into `public`, saying how long, and the shared
/// secret into the first 32 bytes of `premaster`. A share that's off the curve, or of low order, is refused.
fn ecdhe(
    ephemeral: &[u8; 32],
    share: &Share,
    public: &mut [u8; 65],
    premaster: &mut [u8; 4 + 2 * MAX_PSK],
) -> Result<usize, TlsError> {
    let length = public_share(ephemeral, share.group, public)?;
    let peer = &share.key[..share.length];
    let mut shared = match share.group {
        GROUP_X25519 => {
            let peer: &[u8; 32] = peer.try_into().map_err(|_| TlsError::Sent(Alert::IllegalParameter))?;
            SecretKey::from_bytes(*ephemeral)
                .diffie_hellman(peer)
                .map_err(|_| TlsError::Sent(Alert::IllegalParameter))?
        }
        GROUP_SECP256R1 => {
            if peer.len() != 65 || peer[0] != 4 {
                return Err(TlsError::Sent(Alert::IllegalParameter));
            }
            let point: &[u8; 64] = peer[1..].try_into().expect("64 bytes");
            crate::p256::ecdh(ephemeral, point).ok_or(TlsError::Sent(Alert::IllegalParameter))?
        }
        _ => return Err(TlsError::Sent(Alert::IllegalParameter)),
    };
    premaster[..32].copy_from_slice(&shared);
    shared.zeroize();
    Ok(length)
}
