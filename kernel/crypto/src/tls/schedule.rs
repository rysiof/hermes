//! TLS 1.3's key schedule (RFC 8446 §7), for the suites here, which all hash with SHA-256.

use super::CipherSuite;
use crate::aead::{Aead, Aes128Gcm, ChaCha20Poly1305, TAG_LEN, Unauthentic};
use crate::hash::Sha256;
use crate::{hkdf, hmac};
use zeroize::Zeroize;

pub type Secret = [u8; 32];

/// HKDF-Expand-Label: `out` from `secret`, for TLS's `label`, about `context`.
pub fn expand_label(secret: &Secret, label: &[u8], context: &[u8], out: &mut [u8]) {
    let length = (out.len() as u16).to_be_bytes();
    let label_length = [(6 + label.len()) as u8];
    let context_length = [context.len() as u8];
    let info: [&[u8]; 6] = [&length, &label_length, b"tls13 ", label, &context_length, context];
    hkdf::expand_sha256(secret, &info, out).expect("TLS never asks for more than HKDF has");
}

/// Derive-Secret, of a transcript whose hash is `transcript`.
pub fn derive_secret(secret: &Secret, label: &[u8], transcript: &[u8; 32]) -> Secret {
    let mut out = [0; 32];
    expand_label(secret, label, transcript, &mut out);
    out
}

/// What there is before anything's agreed, with no pre-shared key: HKDF-Extract of zeros, salted with zeros.
pub fn early_secret() -> Secret {
    hkdf::extract_sha256(&[0; 32], &[0; 32])
}

fn derived(secret: &Secret) -> Secret {
    derive_secret(secret, b"derived", &Sha256::digest(b""))
}

/// From the early secret and what (EC)DHE agreed.
pub fn handshake_secret(shared: &[u8; 32]) -> Secret {
    hkdf::extract_sha256(&derived(&early_secret()), shared)
}

pub fn master_secret(handshake: &Secret) -> Secret {
    hkdf::extract_sha256(&derived(handshake), &[0; 32])
}

/// The verify_data of a Finished, under the traffic secret of whoever sends it.
pub fn finished(traffic: &Secret, transcript: &[u8; 32]) -> [u8; 32] {
    let mut key = [0; 32];
    expand_label(traffic, b"finished", b"", &mut key);
    let out = hmac::hmac_sha256(&key, transcript);
    key.zeroize();
    out
}

/// After a KeyUpdate.
pub fn next_traffic_secret(traffic: &Secret) -> Secret {
    derive_secret_plain(traffic, b"traffic upd")
}

fn derive_secret_plain(secret: &Secret, label: &[u8]) -> Secret {
    let mut out = [0; 32];
    expand_label(secret, label, b"", &mut out);
    out
}

enum Cipher {
    Aes128Gcm(Aes128Gcm),
    ChaCha20Poly1305(ChaCha20Poly1305),
}

/// One direction's record protection: the key and IV from a traffic secret, and its sequence number.
pub struct RecordKeys {
    cipher: Cipher,
    iv: [u8; 12],
    sequence: u64,
}

impl RecordKeys {
    pub fn new(suite: CipherSuite, traffic: &Secret) -> Self {
        let mut iv = [0; 12];
        expand_label(traffic, b"iv", b"", &mut iv);
        let cipher = match suite {
            CipherSuite::Aes128GcmSha256 => {
                let mut key = [0; 16];
                expand_label(traffic, b"key", b"", &mut key);
                let cipher = Cipher::Aes128Gcm(Aes128Gcm::new(&key));
                key.zeroize();
                cipher
            }
            CipherSuite::ChaCha20Poly1305Sha256 => {
                let mut key = [0; 32];
                expand_label(traffic, b"key", b"", &mut key);
                let cipher = Cipher::ChaCha20Poly1305(ChaCha20Poly1305::new(&key));
                key.zeroize();
                cipher
            }
            _ => unreachable!("TLS 1.3's key schedule only ever has TLS 1.3's suites"),
        };
        Self {
            cipher,
            iv,
            sequence: 0,
        }
    }

    fn aead(&self) -> &dyn Aead {
        match &self.cipher {
            Cipher::Aes128Gcm(aead) => aead,
            Cipher::ChaCha20Poly1305(aead) => aead,
        }
    }

    /// The per-record nonce: the IV with the sequence number, left-padded, XORed into it.
    fn nonce(&self) -> [u8; 12] {
        let mut nonce = self.iv;
        for (byte, sequence) in nonce[4..].iter_mut().zip(self.sequence.to_be_bytes()) {
            *byte ^= sequence;
        }
        nonce
    }

    pub fn seal(&mut self, header: &[u8; 5], data: &mut [u8]) -> [u8; TAG_LEN] {
        let tag = self.aead().seal(&self.nonce(), header, data);
        self.sequence += 1;
        tag
    }

    pub fn open(&mut self, header: &[u8; 5], data: &mut [u8], tag: &[u8; TAG_LEN]) -> Result<(), Unauthentic> {
        self.aead().open(&self.nonce(), header, data, tag)?;
        self.sequence += 1;
        Ok(())
    }
}

impl Drop for RecordKeys {
    fn drop(&mut self) {
        self.iv.zeroize();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::tls::rfc8448 as trace;

    fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
        bytes.try_into().unwrap()
    }

    fn transcript(messages: &[&[u8]]) -> [u8; 32] {
        let mut hash = Sha256::new();
        messages.iter().for_each(|message| hash.update(message));
        hash.finish()
    }

    /// RFC 8448 §3, secret by secret, from the two ephemeral keys and the two hellos.
    #[test]
    fn rfc_8448_secrets() {
        let client = crate::x25519::SecretKey::from_bytes(array(trace::CLIENT_PRIVATE));
        assert_eq!(client.public_key(), trace::CLIENT_PUBLIC);
        let shared = client.diffie_hellman(&array(trace::SERVER_PUBLIC)).unwrap();
        assert_eq!(shared, trace::SHARED_SECRET);
        assert_eq!(early_secret(), trace::EARLY_SECRET);
        let handshake = handshake_secret(&shared);
        assert_eq!(handshake, trace::HANDSHAKE_SECRET);
        let hellos = transcript(&[trace::CLIENT_HELLO, trace::SERVER_HELLO]);
        assert_eq!(
            derive_secret(&handshake, b"c hs traffic", &hellos),
            trace::CLIENT_HANDSHAKE_TRAFFIC
        );
        assert_eq!(
            derive_secret(&handshake, b"s hs traffic", &hellos),
            trace::SERVER_HANDSHAKE_TRAFFIC
        );
        let master = master_secret(&handshake);
        assert_eq!(master, trace::MASTER_SECRET);
        let mut key = [0; 16];
        let mut iv = [0; 12];
        expand_label(&array(trace::SERVER_HANDSHAKE_TRAFFIC), b"key", b"", &mut key);
        expand_label(&array(trace::SERVER_HANDSHAKE_TRAFFIC), b"iv", b"", &mut iv);
        assert_eq!(
            (key.as_slice(), iv.as_slice()),
            (trace::SERVER_HANDSHAKE_KEY, trace::SERVER_HANDSHAKE_IV)
        );
        let all = transcript(&[trace::CLIENT_HELLO, trace::SERVER_HELLO, trace::SERVER_FLIGHT]);
        assert_eq!(
            derive_secret(&master, b"c ap traffic", &all),
            trace::CLIENT_APPLICATION_TRAFFIC
        );
        assert_eq!(
            derive_secret(&master, b"s ap traffic", &all),
            trace::SERVER_APPLICATION_TRAFFIC
        );
        for (secret, key_expected, iv_expected) in [
            (
                trace::CLIENT_HANDSHAKE_TRAFFIC,
                trace::CLIENT_HANDSHAKE_KEY,
                trace::CLIENT_HANDSHAKE_IV,
            ),
            (
                trace::SERVER_APPLICATION_TRAFFIC,
                trace::SERVER_APPLICATION_KEY,
                trace::SERVER_APPLICATION_IV,
            ),
            (
                trace::CLIENT_APPLICATION_TRAFFIC,
                trace::CLIENT_APPLICATION_KEY,
                trace::CLIENT_APPLICATION_IV,
            ),
        ] {
            expand_label(&array(secret), b"key", b"", &mut key);
            expand_label(&array(secret), b"iv", b"", &mut iv);
            assert_eq!((key.as_slice(), iv.as_slice()), (key_expected, iv_expected));
        }
        let mut finished_key = [0; 32];
        expand_label(
            &array(trace::SERVER_HANDSHAKE_TRAFFIC),
            b"finished",
            b"",
            &mut finished_key,
        );
        assert_eq!(finished_key, trace::SERVER_FINISHED_KEY);
        expand_label(
            &array(trace::CLIENT_HANDSHAKE_TRAFFIC),
            b"finished",
            b"",
            &mut finished_key,
        );
        assert_eq!(finished_key, trace::CLIENT_FINISHED_KEY);
        let server = crate::x25519::SecretKey::from_bytes(array(trace::SERVER_PRIVATE));
        assert_eq!(
            server.diffie_hellman(&array(trace::CLIENT_PUBLIC)).unwrap(),
            trace::SHARED_SECRET
        );
    }

    /// The server's encrypted flight opens with its handshake keys to what the trace says it is, and the
    /// client's Finished, sealed with the client's, comes out byte for byte as the trace's record.
    #[test]
    fn rfc_8448_records() {
        let record = trace::SERVER_FLIGHT_RECORD;
        let header: [u8; 5] = array(&record[..5]);
        let mut body = record[5..record.len() - 16].to_vec();
        let mut keys = RecordKeys::new(CipherSuite::Aes128GcmSha256, &array(trace::SERVER_HANDSHAKE_TRAFFIC));
        keys.open(&header, &mut body, &array(&record[record.len() - 16..]))
            .unwrap();
        // The inner content type, handshake, follows the messages.
        assert_eq!(body.last(), Some(&22));
        assert_eq!(&body[..body.len() - 1], trace::SERVER_FLIGHT);

        let flight = trace::SERVER_FLIGHT;
        let finished_at = flight.len() - 36;
        assert_eq!(flight[finished_at], 20);
        let before_finished = transcript(&[trace::CLIENT_HELLO, trace::SERVER_HELLO, &flight[..finished_at]]);
        assert_eq!(
            finished(&array(trace::SERVER_HANDSHAKE_TRAFFIC), &before_finished),
            flight[finished_at + 4..]
        );
        let all = transcript(&[trace::CLIENT_HELLO, trace::SERVER_HELLO, flight]);
        let client_finished = finished(&array(trace::CLIENT_HANDSHAKE_TRAFFIC), &all);
        assert_eq!(client_finished, trace::CLIENT_FINISHED[4..]);

        let mut keys = RecordKeys::new(CipherSuite::Aes128GcmSha256, &array(trace::CLIENT_HANDSHAKE_TRAFFIC));
        let mut body = [trace::CLIENT_FINISHED, &[22]].concat();
        let header: [u8; 5] = [23, 3, 3, 0, (body.len() + 16) as u8];
        let tag = keys.seal(&header, &mut body);
        assert_eq!([header.as_slice(), &body, &tag].concat(), trace::CLIENT_FINISHED_RECORD);
    }

    /// Application data both ways, the second record of the server's under its application keys, after
    /// its NewSessionTicket.
    #[test]
    fn rfc_8448_application_data() {
        let mut client = RecordKeys::new(CipherSuite::Aes128GcmSha256, &array(trace::CLIENT_APPLICATION_TRAFFIC));
        let mut body = [trace::CLIENT_DATA, &[23]].concat();
        let header = array(&trace::CLIENT_DATA_RECORD[..5]);
        let tag = client.seal(&header, &mut body);
        assert_eq!([header.as_slice(), &body, &tag].concat(), trace::CLIENT_DATA_RECORD);

        let mut server = RecordKeys::new(CipherSuite::Aes128GcmSha256, &array(trace::SERVER_APPLICATION_TRAFFIC));
        for (record, inner) in [(trace::SERVER_TICKET_RECORD, 22), (trace::SERVER_DATA_RECORD, 23)] {
            let mut body = record[5..record.len() - 16].to_vec();
            server
                .open(&array(&record[..5]), &mut body, &array(&record[record.len() - 16..]))
                .unwrap();
            assert_eq!(body.last(), Some(&inner));
            if inner == 23 {
                assert_eq!(&body[..body.len() - 1], trace::SERVER_DATA);
            }
        }

        // The client's close_notify, a warning, sealed after its one record of data.
        let mut body = [&[1u8, 0][..], &[21]].concat();
        let header = array(&trace::CLIENT_ALERT_RECORD[..5]);
        let tag = client.seal(&header, &mut body);
        assert_eq!([header.as_slice(), &body, &tag].concat(), trace::CLIENT_ALERT_RECORD);
    }
}
