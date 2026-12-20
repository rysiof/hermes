//! A client's side of the handshake, RFC 8446 §4, from its ClientHello to its Finished.

use super::codec::Reader;
use super::*;

impl<'a> Core<'a> {
    fn client_config(&self) -> ClientConfig<'a> {
        match self.role {
            Role::Client(config) => config,
            Role::Server(_) => unreachable!("only a client is in a client's states"),
        }
    }

    pub(super) fn send_client_hello(&mut self, config: &ClientConfig<'_>, out: &mut Out<'_>) -> Result<(), TlsError> {
        // TLS 1.3's key share, which is an X25519 multiplication, only if 1.3 is offered at all.
        let public = config
            .offers_where(false, CipherSuite::is_tls13)
            .then(|| self.key_share.public_key());
        let random = self.random;
        out.handshake(None, &mut self.transcript, CLIENT_HELLO, |w| {
            write_client_hello(w, config, &random, public.as_ref(), None)
        })
    }

    /// The version a ServerHello says: its supported_versions if it has one, as TLS 1.3's does, and its
    /// legacy version otherwise.
    fn server_hello_version(body: &[u8]) -> Result<u16, TlsError> {
        let mut reader = Reader::new(body);
        let legacy = reader.u16()?;
        let _random: [u8; 32] = reader.array()?;
        let _session_id = reader.vec8()?;
        let _suite = reader.u16()?;
        let _compression = reader.u8()?;
        if reader.is_empty() {
            return Ok(legacy);
        }
        let mut list = Reader::new(reader.vec16()?);
        while !list.is_empty() {
            let kind = list.u16()?;
            let mut data = Reader::new(list.vec16()?);
            if kind == EXTENSION_SUPPORTED_VERSIONS {
                return Ok(data.u16()?);
            }
        }
        Ok(legacy)
    }

    pub(super) fn client_server_hello(
        &mut self,
        message: &[u8],
        body: &[u8],
        out: &mut Out<'_>,
    ) -> Result<bool, TlsError> {
        let config = self.client_config();
        if Self::server_hello_version(body)? == TLS12 {
            // TLS 1.2, if it was offered: its handshake takes over from here, with the hello so far.
            if !config.offers_where(false, |suite| !suite.is_tls13()) {
                return Err(TlsError::Sent(Alert::ProtocolVersion));
            }
            let offered_tls13 = config.offers_where(false, CipherSuite::is_tls13);
            let transcript = core::mem::take(&mut self.transcript);
            self.v12 = Some(v12::Handshake::client_after_hello(
                config,
                self.random,
                self.secrets.ephemeral,
                transcript,
                offered_tls13,
                false,
            ));
            return self.tls12_takes_over::<false>(SERVER_HELLO, message, out);
        }
        let mut reader = Reader::new(body);
        if reader.u16()? != LEGACY_VERSION {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let random: [u8; 32] = reader.array()?;
        let session_id = reader.vec8()?;
        let suite = reader.u16()?;
        let compression = reader.u8()?;
        let list = reader.vec16()?;
        reader.finish()?;
        if random == HELLO_RETRY_REQUEST {
            // It wants a key for another group, as X25519 is the only one there is.
            return Err(TlsError::Sent(Alert::HandshakeFailure));
        }
        if !session_id.is_empty() || compression != 0 {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let suite = CipherSuite::from_code(suite)
            .filter(|suite| suite.is_tls13() && config.cipher_suites.contains(suite))
            .ok_or(TlsError::Sent(Alert::IllegalParameter))?;
        let mut version = None;
        let mut share = None;
        extensions(list, |kind, mut data| {
            match kind {
                EXTENSION_SUPPORTED_VERSIONS => version = Some(data.u16()?),
                EXTENSION_KEY_SHARE => {
                    if data.u16()? != GROUP_X25519 {
                        return Err(TlsError::Sent(Alert::IllegalParameter));
                    }
                    let key: [u8; 32] = data
                        .vec16()?
                        .try_into()
                        .map_err(|_| TlsError::Sent(Alert::IllegalParameter))?;
                    share = Some(key);
                }
                _ => return Err(TlsError::Sent(Alert::UnsupportedExtension)),
            }
            Ok(data.finish()?)
        })?;
        match version {
            Some(TLS13) => {}
            Some(_) => return Err(TlsError::Sent(Alert::IllegalParameter)),
            // A server of TLS 1.2 or older, which isn't spoken here.
            None => return Err(TlsError::Sent(Alert::ProtocolVersion)),
        }
        let share = share.ok_or(TlsError::Sent(Alert::MissingExtension))?;
        let mut shared = self
            .key_share
            .diffie_hellman(&share)
            .map_err(|_| TlsError::Sent(Alert::IllegalParameter))?;
        self.transcript.update(message);
        self.suite = suite;
        self.handshake_secrets(&shared);
        shared.zeroize();
        self.read = Keys::Tls13(RecordKeys::new(suite, &self.secrets.server_handshake));
        self.write = Keys::Tls13(RecordKeys::new(suite, &self.secrets.client_handshake));
        self.state = State::ClientWaitEncryptedExtensions;
        Ok(true)
    }

    pub(super) fn client_encrypted_extensions(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let mut reader = Reader::new(body);
        let list = reader.vec16()?;
        reader.finish()?;
        let offered = self.client_config().alpn;
        let mut alpn = None;
        extensions(list, |kind, data| match kind {
            // The server's saying it used the name, with nothing in it.
            EXTENSION_SERVER_NAME => Ok(data.finish()?),
            // What it would rather have, for next time.
            EXTENSION_SUPPORTED_GROUPS => Ok(()),
            // Only an answer to what was offered (RFC 8446 §4.2).
            EXTENSION_ALPN if !offered.is_empty() => {
                alpn = Some(check_alpn(data, offered)?);
                Ok(())
            }
            _ => Err(TlsError::Sent(Alert::UnsupportedExtension)),
        })?;
        self.alpn = alpn;
        self.transcript.update(message);
        self.state = State::ClientWaitCertificate;
        Ok(false)
    }

    /// The server wants a client certificate, which this client hasn't got: it'll say so with an empty
    /// one, and the server can decide.
    pub(super) fn client_certificate_request(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let mut reader = Reader::new(body);
        let context = reader.vec8()?;
        let _extensions = reader.vec16()?;
        reader.finish()?;
        let mut copy = [0; 255];
        copy[..context.len()].copy_from_slice(context);
        self.certificate_requested = Some((copy, context.len()));
        self.transcript.update(message);
        Ok(false)
    }

    pub(super) fn client_certificate(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let config = self.client_config();
        let mut reader = Reader::new(body);
        if !reader.vec8()?.is_empty() {
            return Err(TlsError::Sent(Alert::IllegalParameter));
        }
        let mut list = Reader::new(reader.vec24()?);
        reader.finish()?;
        let mut chain: [&[u8]; x509::MAX_CHAIN] = [&[]; x509::MAX_CHAIN];
        let mut count = 0;
        while !list.is_empty() {
            let certificate = list.vec24()?;
            // Extensions of each, such as OCSP status, none of which were asked for.
            let _extensions = list.vec16()?;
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
        let key =
            x509::verify_chain(&chain[..count], config.server_name, &config.trust).map_err(TlsError::Certificate)?;
        self.peer_key = Some(PeerKey::of(key));
        self.transcript.update(message);
        self.state = State::ClientWaitCertificateVerify;
        Ok(false)
    }

    pub(super) fn client_certificate_verify(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let config = self.client_config();
        let mut reader = Reader::new(body);
        let code = reader.u16()?;
        let signature = reader.vec16()?;
        reader.finish()?;
        let scheme = config
            .signature_schemes
            .iter()
            .find(|scheme| scheme.code() == code)
            .ok_or(TlsError::Sent(Alert::IllegalParameter))?;
        let content = verify_content(SERVER_CONTEXT, &self.transcript.peek());
        let key = self.peer_key.as_ref().expect("a certificate came first");
        key.public_key()
            .verify(scheme.algorithm(), &content, signature)
            .map_err(|_| TlsError::Sent(Alert::DecryptError))?;
        self.transcript.update(message);
        self.state = State::ClientWaitFinished;
        Ok(false)
    }

    /// The server's Finished, and then the client's own flight: an empty certificate if one was asked
    /// for, and its Finished.
    pub(super) fn client_finished(&mut self, message: &[u8], body: &[u8], out: &mut Out<'_>) -> Result<bool, TlsError> {
        let expected = schedule::finished(&self.secrets.server_handshake, &self.transcript.peek());
        if !crate::ct::eq(body, &expected) {
            return Err(TlsError::Sent(Alert::DecryptError));
        }
        self.transcript.update(message);
        self.application_secrets();
        if let Some((context, length)) = self.certificate_requested {
            out.handshake(self.write.tls13(), &mut self.transcript, CERTIFICATE, |w| {
                w.vector(1, |w| w.bytes(&context[..length]))?;
                w.vector(3, |_| Ok(()))
            })?;
        }
        let finished = self.finished(&self.secrets.client_handshake);
        out.handshake(self.write.tls13(), &mut self.transcript, FINISHED, |w| {
            w.bytes(&finished)
        })?;
        self.read = Keys::Tls13(RecordKeys::new(self.suite, &self.secrets.server_application));
        self.write = Keys::Tls13(RecordKeys::new(self.suite, &self.secrets.client_application));
        self.secrets.client_handshake.zeroize();
        self.secrets.server_handshake.zeroize();
        self.state = State::Connected;
        Ok(true)
    }
}
