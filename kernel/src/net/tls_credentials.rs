//! Zephyr's TLS credentials (`TLS_CREDENTIALS`): what TLS and DTLS connections are configured with, each
//! added under a security tag, so that a connection names tags, as Zephyr's `TLS_SEC_TAG_LIST` does, rather
//! than carrying certificates and keys itself.
//!
//! ```ignore
//! tls_credentials::add(1, CredentialType::CaCertificate, CA_DER)?;
//! tls_credentials::add(2, CredentialType::Psk, &PSK)?;
//! tls_credentials::add(2, CredentialType::PskId, b"device-7")?;
//! let credentials = Credentials::from_tags(&[1, 2])?;
//! let config = credentials.client_config("server.example", hermes::net::tls::TLS12_SUITES);
//! ```
//!
//! As Zephyr's volatile backend: what's added is borrowed, not copied, so it has to live for ever, and
//! there's one credential of each type under a tag. Certificates are DER; a private key is DER too, PKCS #8
//! of Ed25519 or P-256, or SEC 1 of P-256. `TLS_MAX_CREDENTIALS_NUMBER` says how many there can be in all.

use crate::sync::Locked;
use crate::time::Timeout;
use hermes_crypto::tls::{CipherSuite, ClientConfig, Psk};
#[cfg(CONFIG_NET_TLS_SERVER)]
use hermes_crypto::tls::{ServerConfig, ServerKey};
use hermes_crypto::x509::{self, PrivateKey};
use hermes_crypto::{ed25519, p256};

/// Zephyr's `sec_tag_t`.
pub type SecTag = u32;

/// What a credential is, as Zephyr's `tls_credential_type`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CredentialType {
    /// A certificate trusted to issue a peer's: a trust anchor.
    CaCertificate,
    /// This end's own certificate. Under several tags, they make a chain, in the order the tags are given.
    PublicCertificate,
    /// The key of this end's certificate.
    PrivateKey,
    /// A pre-shared key, which needs a `PskId` under the same tag.
    Psk,
    PskId,
}

/// Why a credential can't be added or used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CredentialError {
    /// Zephyr's `-ENOMEM`: `TLS_MAX_CREDENTIALS_NUMBER` are already held.
    NoSpace,
    /// `-EEXIST`: the tag already has one of the type.
    Exists,
    /// `-ENOENT`: a tag with nothing under it, or nothing of the type to delete.
    NotFound,
    /// Empty, a key that can't be read, a PSK without its identity or longer than `MAX_PSK`, or more of
    /// something than a connection can take.
    Invalid,
}

const MAX: usize = hermes_config::TLS_MAX_CREDENTIALS_NUMBER as usize;

#[derive(Clone, Copy)]
struct Entry {
    tag: SecTag,
    kind: CredentialType,
    data: &'static [u8],
}

static STORE: Locked<[Option<Entry>; MAX]> = Locked::new([None; MAX]);

/// Zephyr's `tls_credential_add`.
pub fn add(tag: SecTag, kind: CredentialType, data: &'static [u8]) -> Result<(), CredentialError> {
    if data.is_empty() {
        return Err(CredentialError::Invalid);
    }
    let mut store = STORE.lock(Timeout::Forever).expect("not held by this thread");
    if store
        .iter()
        .flatten()
        .any(|entry| entry.tag == tag && entry.kind == kind)
    {
        return Err(CredentialError::Exists);
    }
    let free = store
        .iter_mut()
        .find(|slot| slot.is_none())
        .ok_or(CredentialError::NoSpace)?;
    *free = Some(Entry { tag, kind, data });
    Ok(())
}

/// Zephyr's `tls_credential_delete`.
pub fn delete(tag: SecTag, kind: CredentialType) -> Result<(), CredentialError> {
    let mut store = STORE.lock(Timeout::Forever).expect("not held by this thread");
    let slot = store
        .iter_mut()
        .find(|slot| slot.is_some_and(|entry| entry.tag == tag && entry.kind == kind))
        .ok_or(CredentialError::NotFound)?;
    *slot = None;
    Ok(())
}

/// Zephyr's `tls_credential_get`, but borrowed rather than copied.
pub fn get(tag: SecTag, kind: CredentialType) -> Option<&'static [u8]> {
    let store = STORE.lock(Timeout::Forever).expect("not held by this thread");
    store
        .iter()
        .flatten()
        .find(|entry| entry.tag == tag && entry.kind == kind)
        .map(|entry| entry.data)
}

/// This end's key, read from its credential.
#[cfg_attr(not(CONFIG_NET_TLS_SERVER), allow(dead_code))]
enum Key {
    Ed25519(ed25519::SigningKey),
    P256(p256::SigningKey),
}

/// What a list of tags gives a connection: trust anchors, this end's chain and key, and PSKs.
pub struct Credentials {
    anchors: [&'static [u8]; MAX],
    anchor_count: usize,
    #[cfg_attr(not(CONFIG_NET_TLS_SERVER), allow(dead_code))]
    chain: [&'static [u8]; MAX],
    chain_count: usize,
    #[cfg_attr(not(CONFIG_NET_TLS_SERVER), allow(dead_code))]
    key: Option<Key>,
    psks: [Psk<'static>; MAX],
    psk_count: usize,
}

impl Credentials {
    /// Gathers what `tags` have, in order. A tag with nothing under it is `NotFound`, as a connection
    /// configured with it would otherwise find out only when it failed.
    pub fn from_tags(tags: &[SecTag]) -> Result<Self, CredentialError> {
        const NONE: Psk<'static> = Psk {
            identity: &[],
            key: &[],
        };
        let mut credentials = Self {
            anchors: [&[]; MAX],
            anchor_count: 0,
            chain: [&[]; MAX],
            chain_count: 0,
            key: None,
            psks: [NONE; MAX],
            psk_count: 0,
        };
        for &tag in tags {
            let mut found = false;
            let mut each = |kind| {
                let data = get(tag, kind);
                found |= data.is_some();
                data
            };
            let ca = each(CredentialType::CaCertificate);
            let own = each(CredentialType::PublicCertificate);
            let key = each(CredentialType::PrivateKey);
            let psk = each(CredentialType::Psk);
            let identity = each(CredentialType::PskId);
            if !found {
                return Err(CredentialError::NotFound);
            }
            // The same tag twice would be more of something than there's room for.
            if credentials.anchor_count == MAX || credentials.chain_count == MAX || credentials.psk_count == MAX {
                return Err(CredentialError::Invalid);
            }
            if let Some(ca) = ca {
                credentials.anchors[credentials.anchor_count] = ca;
                credentials.anchor_count += 1;
            }
            if let Some(own) = own {
                credentials.chain[credentials.chain_count] = own;
                credentials.chain_count += 1;
            }
            if let Some(key) = key {
                if credentials.key.is_some() {
                    return Err(CredentialError::Invalid);
                }
                credentials.key = Some(match x509::private_key(key).map_err(|_| CredentialError::Invalid)? {
                    PrivateKey::Ed25519(seed) => Key::Ed25519(ed25519::SigningKey::from_seed(&seed)),
                    PrivateKey::P256(scalar) => {
                        Key::P256(p256::SigningKey::from_secret(&scalar).map_err(|_| CredentialError::Invalid)?)
                    }
                });
            }
            match (psk, identity) {
                (None, None) => {}
                (Some(key), Some(identity)) if key.len() <= hermes_crypto::tls::MAX_PSK => {
                    credentials.psks[credentials.psk_count] = Psk { identity, key };
                    credentials.psk_count += 1;
                }
                _ => return Err(CredentialError::Invalid),
            }
        }
        Ok(credentials)
    }

    /// Whether the tags had a PSK.
    pub fn has_psk(&self) -> bool {
        self.psk_count > 0
    }

    /// The trust anchors, which is what a peer's certificate is checked against.
    pub fn anchors(&self) -> &[&'static [u8]] {
        &self.anchors[..self.anchor_count]
    }

    /// A client of `hostname` (Zephyr's `TLS_HOSTNAME`), checking its certificate against these tags'
    /// anchors, and with the first PSK, if any, for `suites` (`TLS_CIPHERSUITE_LIST`).
    pub fn client_config<'a>(&'a self, hostname: &'a str, suites: &'a [CipherSuite]) -> ClientConfig<'a> {
        let mut config = ClientConfig::new(hostname, self.anchors());
        config.cipher_suites = suites;
        config.psk = self.psks[..self.psk_count].first().copied();
        config
    }

    /// A server of `suites` with these tags' certificate chain and key, and all their PSKs.
    #[cfg(CONFIG_NET_TLS_SERVER)]
    pub fn server_config<'a>(&'a self, suites: &'a [CipherSuite]) -> ServerConfig<'a> {
        ServerConfig {
            certificate_chain: &self.chain[..self.chain_count],
            key: self.key.as_ref().map(|key| match key {
                Key::Ed25519(key) => ServerKey::Ed25519(key),
                Key::P256(key) => ServerKey::P256(key),
            }),
            cipher_suites: suites,
            psks: &self.psks[..self.psk_count],
            alpn: &[],
        }
    }
}
