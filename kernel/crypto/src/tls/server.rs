//! A server's side of the handshake, RFC 8446 §4: one ClientHello in, its whole flight out, and the
//! client's Finished in.

use super::codec::Reader;
use super::*;

impl<'a> Core<'a> {
    fn server_config(&self) -> ServerConfig<'a> {
        match self.role {
            Role::Server(config) => config,
            Role::Client(_) => unreachable!("only a server is in a server's states"),
        }
    }

    pub(super) fn server_client_hello(
        &mut self,
        message: &[u8],
        body: &[u8],
        out: &mut Out<'_>,
    ) -> Result<bool, TlsError> {
        let config = self.server_config();
        let mut reader = Reader::new(body);
        let _legacy_version = reader.u16()?;
        let _random: [u8; 32] = reader.array()?;
        let session_id = reader.vec8()?;
        let suites = reader.vec16()?;
        let compression = reader.vec8()?;
        let list = reader.vec16()?;
        reader.finish()?;
        if session_id.len() > 32 || suites.is_empty() || suites.len() % 2 != 0 {
            return Err(TlsError::Sent(Alert::DecodeError));
        }
        if compression != [0] {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let (mut tls13, mut ed25519, mut share) = (false, false, None);
        extensions(list, |kind, mut data| {
            match kind {
                EXTENSION_SUPPORTED_VERSIONS => {
                    let mut versions = Reader::new(data.vec8()?);
                    while !versions.is_empty() {
                        tls13 |= versions.u16()? == TLS13;
                    }
                }
                EXTENSION_SIGNATURE_ALGORITHMS => {
                    let mut schemes = Reader::new(data.vec16()?);
                    while !schemes.is_empty() {
                        ed25519 |= schemes.u16()? == SignatureScheme::Ed25519.code();
                    }
                }
                EXTENSION_KEY_SHARE => {
                    let mut shares = Reader::new(data.vec16()?);
                    while !shares.is_empty() {
                        let group = shares.u16()?;
                        let key = shares.vec16()?;
                        if group == GROUP_X25519 && share.is_none() {
                            let key: [u8; 32] = key.try_into().map_err(|_| TlsError::Sent(Alert::IllegalParameter))?;
                            share = Some(key);
                        }
                    }
                }
                // Anything else, such as a ticket to resume with or early data, is what this server doesn't
                // do, and is entitled to ignore.
                _ => return Ok(()),
            }
            Ok(data.finish()?)
        })?;
        if !tls13 {
            return Err(TlsError::Sent(Alert::ProtocolVersion));
        }
        let suite = config
            .cipher_suites
            .iter()
            .copied()
            .find(|suite| suites.chunks(2).any(|code| code == suite.code().to_be_bytes()))
            .ok_or(TlsError::Sent(Alert::HandshakeFailure))?;
        // No HelloRetryRequest to ask for an X25519 key: a client without one is refused.
        let share = share.ok_or(TlsError::Sent(Alert::HandshakeFailure))?;
        if !ed25519 {
            return Err(TlsError::Sent(Alert::HandshakeFailure));
        }
        let mut shared = self
            .key_share
            .diffie_hellman(&share)
            .map_err(|_| TlsError::Sent(Alert::IllegalParameter))?;
        self.transcript.update(message);
        self.suite = suite;
        self.session_id[..session_id.len()].copy_from_slice(session_id);
        self.session_id_length = session_id.len();

        let public = self.key_share.public_key();
        let random = self.random;
        out.handshake(None, &mut self.transcript, SERVER_HELLO, |w| {
            w.u16(LEGACY_VERSION)?;
            w.bytes(&random)?;
            w.vector(1, |w| w.bytes(session_id))?;
            w.u16(suite.code())?;
            w.u8(0)?;
            w.vector(2, |w| {
                extension(w, EXTENSION_SUPPORTED_VERSIONS, |w| w.u16(TLS13))?;
                extension(w, EXTENSION_KEY_SHARE, |w| {
                    w.u16(GROUP_X25519)?;
                    w.vector(2, |w| w.bytes(&public))
                })
            })
        })?;
        // A client with a session ID is in middlebox compatibility mode, and is owed one of these.
        if !session_id.is_empty() {
            out.record(None, CONTENT_CHANGE_CIPHER_SPEC, None, |w| w.u8(1))?;
        }
        self.handshake_secrets(&shared);
        shared.zeroize();
        self.read = Some(RecordKeys::new(suite, &self.secrets.client_handshake));
        self.write = Some(RecordKeys::new(suite, &self.secrets.server_handshake));

        out.handshake(self.write.as_mut(), &mut self.transcript, ENCRYPTED_EXTENSIONS, |w| {
            w.vector(2, |_| Ok(()))
        })?;
        out.handshake(self.write.as_mut(), &mut self.transcript, CERTIFICATE, |w| {
            w.vector(1, |_| Ok(()))?;
            w.vector(3, |w| {
                config.certificate_chain.iter().try_for_each(|certificate| {
                    w.vector(3, |w| w.bytes(certificate))?;
                    w.vector(2, |_| Ok(()))
                })
            })
        })?;
        let signature = config
            .key
            .sign(&verify_content(SERVER_CONTEXT, &self.transcript.peek()));
        out.handshake(self.write.as_mut(), &mut self.transcript, CERTIFICATE_VERIFY, |w| {
            w.u16(SignatureScheme::Ed25519.code())?;
            w.vector(2, |w| w.bytes(&signature))
        })?;
        let finished = schedule::finished(&self.secrets.server_handshake, &self.transcript.peek());
        out.handshake(self.write.as_mut(), &mut self.transcript, FINISHED, |w| {
            w.bytes(&finished)
        })?;
        self.application_secrets();
        self.write = Some(RecordKeys::new(suite, &self.secrets.server_application));
        self.state = State::ServerWaitFinished;
        Ok(true)
    }

    pub(super) fn server_finished(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let expected = schedule::finished(&self.secrets.client_handshake, &self.transcript.peek());
        if !crate::ct::eq(body, &expected) {
            return Err(TlsError::Sent(Alert::DecryptError));
        }
        self.transcript.update(message);
        self.read = Some(RecordKeys::new(self.suite, &self.secrets.client_application));
        self.secrets.client_handshake.zeroize();
        self.secrets.server_handshake.zeroize();
        self.state = State::Connected;
        Ok(true)
    }
}
