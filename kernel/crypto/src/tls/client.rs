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
        let public = self.key_share.public_key();
        let random = self.random;
        out.handshake(None, &mut self.transcript, CLIENT_HELLO, |w| {
            w.u16(LEGACY_VERSION)?;
            w.bytes(&random)?;
            // No session ID, so no middlebox compatibility mode: nothing has to be pretended.
            w.vector(1, |_| Ok(()))?;
            w.vector(2, |w| {
                config.cipher_suites.iter().try_for_each(|suite| w.u16(suite.code()))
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
                extension(w, EXTENSION_SUPPORTED_GROUPS, |w| w.vector(2, |w| w.u16(GROUP_X25519)))?;
                extension(w, EXTENSION_SIGNATURE_ALGORITHMS, |w| {
                    w.vector(2, |w| {
                        config
                            .signature_schemes
                            .iter()
                            .try_for_each(|scheme| w.u16(scheme.code()))
                    })
                })?;
                extension(w, EXTENSION_SUPPORTED_VERSIONS, |w| w.vector(1, |w| w.u16(TLS13)))?;
                extension(w, EXTENSION_KEY_SHARE, |w| {
                    w.vector(2, |w| {
                        w.u16(GROUP_X25519)?;
                        w.vector(2, |w| w.bytes(&public))
                    })
                })
            })
        })
    }

    pub(super) fn client_server_hello(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let config = self.client_config();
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
            .filter(|suite| config.cipher_suites.contains(suite))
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
        self.read = Some(RecordKeys::new(suite, &self.secrets.server_handshake));
        self.write = Some(RecordKeys::new(suite, &self.secrets.client_handshake));
        self.state = State::ClientWaitEncryptedExtensions;
        Ok(true)
    }

    pub(super) fn client_encrypted_extensions(&mut self, message: &[u8], body: &[u8]) -> Result<bool, TlsError> {
        let mut reader = Reader::new(body);
        let list = reader.vec16()?;
        reader.finish()?;
        extensions(list, |kind, data| match kind {
            // The server's saying it used the name, with nothing in it.
            EXTENSION_SERVER_NAME => Ok(data.finish()?),
            // What it would rather have, for next time.
            EXTENSION_SUPPORTED_GROUPS => Ok(()),
            _ => Err(TlsError::Sent(Alert::UnsupportedExtension)),
        })?;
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
            out.handshake(self.write.as_mut(), &mut self.transcript, CERTIFICATE, |w| {
                w.vector(1, |w| w.bytes(&context[..length]))?;
                w.vector(3, |_| Ok(()))
            })?;
        }
        let finished = schedule::finished(&self.secrets.client_handshake, &self.transcript.peek());
        out.handshake(self.write.as_mut(), &mut self.transcript, FINISHED, |w| {
            w.bytes(&finished)
        })?;
        self.read = Some(RecordKeys::new(self.suite, &self.secrets.server_application));
        self.write = Some(RecordKeys::new(self.suite, &self.secrets.client_application));
        self.secrets.client_handshake.zeroize();
        self.secrets.server_handshake.zeroize();
        self.state = State::Connected;
        Ok(true)
    }
}
