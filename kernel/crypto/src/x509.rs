//! X.509 certificates (RFC 5280), as far as a TLS client needs to trust a server: a chain from the leaf
//! to a trust anchor built into the image, each signed by the next, for the name it was asked for.
//!
//! What's supported is narrow, and says so rather than guessing:
//!
//! - Keys and signatures: Ed25519, and ECDSA on P-256 with SHA-256 or SHA-384. **No RSA**, so a chain with
//!   an RSA certificate anywhere in it is refused, as is one with a P-384 key.
//! - Names: the leaf's `subjectAltName` DNS names, with a `*` only as the whole of the leftmost label, and
//!   its IP addresses. The subject's common name is never looked at, as RFC 6125 says.
//! - Extensions: basic constraints, with path lengths, key usage, extended key usage, and the subject
//!   alternative name. Any other extension that's marked critical makes the certificate refused, which
//!   includes name constraints.
//! - Time: each certificate's validity, if the caller knows the time. Without it, none is checked.
//! - Revocation: none at all. No CRLs, no OCSP.
//!
//! Issuers are found by comparing names byte for byte, which is all RFC 5280 asks of a conforming CA.

use crate::der::{self, Element, Malformed, Reader};
use crate::{ed25519, hash, p256};

/// Why a certificate or chain isn't trusted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum X509Error {
    Malformed,
    /// A key or signature algorithm this doesn't do, such as RSA.
    Unsupported,
    /// An extension marked critical that this doesn't understand.
    UnknownCritical,
    /// A signature that doesn't verify.
    BadSignature,
    /// Outside its validity.
    Expired,
    NotYetValid,
    /// The leaf isn't for that name.
    WrongName,
    /// Nothing it chains to is a trust anchor.
    UnknownIssuer,
    /// An issuer that isn't a CA, or can't sign certificates, or a path longer than one allows.
    NotACa,
    /// A leaf that can't be used for signing, or not for a server.
    BadUsage,
    /// More certificates than are allowed in a chain.
    TooLong,
}

impl From<Malformed> for X509Error {
    fn from(_: Malformed) -> Self {
        Self::Malformed
    }
}

const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const OID_ANY_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25, 0x00];
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

/// keyUsage's bits, numbered from the first.
pub const DIGITAL_SIGNATURE: u32 = 1 << 0;
pub const KEY_CERT_SIGN: u32 = 1 << 5;

/// The most certificates a chain can have, the anchor not counted.
pub const MAX_CHAIN: usize = 5;

/// A public key of a kind this can check signatures with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PublicKey<'a> {
    Ed25519([u8; 32]),
    /// SEC 1's encoding of the point.
    P256(&'a [u8]),
}

/// How a certificate was signed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignatureAlgorithm {
    Ed25519,
    EcdsaSha256,
    EcdsaSha384,
}

impl PublicKey<'_> {
    /// Whether `signature` is this key's, by `algorithm`, of `message`. ECDSA's is DER, as X.509 and TLS
    /// both write it.
    pub fn verify(&self, algorithm: SignatureAlgorithm, message: &[u8], signature: &[u8]) -> Result<(), X509Error> {
        let ok = match (self, algorithm) {
            (PublicKey::Ed25519(key), SignatureAlgorithm::Ed25519) => {
                let signature = signature.try_into().map_err(|_| X509Error::BadSignature)?;
                ed25519::verify(key, message, signature).is_ok()
            }
            (PublicKey::P256(key), SignatureAlgorithm::EcdsaSha256) => {
                p256::verify_sha256(key, message, signature, p256::Encoding::Der).is_ok()
            }
            (PublicKey::P256(key), SignatureAlgorithm::EcdsaSha384) => {
                let digest = hash::sha384(message);
                p256::verify_digest(key, &digest, signature, p256::Encoding::Der).is_ok()
            }
            _ => false,
        };
        if ok { Ok(()) } else { Err(X509Error::BadSignature) }
    }
}

/// A certificate, read but not yet trusted. Everything borrows from its DER.
#[derive(Clone, Copy, Debug)]
pub struct Certificate<'a> {
    /// The signed part, header and all.
    pub tbs: &'a [u8],
    pub signature_algorithm: SignatureAlgorithm,
    pub signature: &'a [u8],
    /// Names as DER, to be compared byte for byte.
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    pub not_before: i64,
    pub not_after: i64,
    pub public_key: Option<PublicKey<'a>>,
    pub is_ca: bool,
    pub path_length: Option<u32>,
    pub key_usage: Option<u32>,
    /// Whether the extended key usage, if there is one, allows a TLS server.
    pub server_auth: bool,
    /// The GeneralNames of the subject alternative name, if there is one.
    pub alt_names: Option<&'a [u8]>,
}

fn algorithm(element: &Element<'_>) -> Result<SignatureAlgorithm, X509Error> {
    let mut reader = element.reader();
    let oid = reader.expect(der::OID)?;
    // RFC 8410 and RFC 5758: no parameters at all, not even NULL.
    reader.finish()?;
    match oid.value {
        OID_ED25519 => Ok(SignatureAlgorithm::Ed25519),
        OID_ECDSA_SHA256 => Ok(SignatureAlgorithm::EcdsaSha256),
        OID_ECDSA_SHA384 => Ok(SignatureAlgorithm::EcdsaSha384),
        _ => Err(X509Error::Unsupported),
    }
}

/// The key in a SubjectPublicKeyInfo, or `None` if it's of a kind this can't use.
fn public_key<'a>(spki: &Element<'a>) -> Result<Option<PublicKey<'a>>, X509Error> {
    let mut reader = spki.reader();
    let algorithm = reader.expect(der::SEQUENCE)?;
    let key = der::whole_bytes(&reader.expect(der::BIT_STRING)?)?;
    reader.finish()?;
    let mut algorithm = algorithm.reader();
    let oid = algorithm.expect(der::OID)?;
    Ok(match oid.value {
        OID_ED25519 => {
            algorithm.finish()?;
            Some(PublicKey::Ed25519(key.try_into().map_err(|_| X509Error::Malformed)?))
        }
        OID_EC_PUBLIC_KEY => {
            let curve = algorithm.read()?;
            algorithm.finish()?;
            (curve.tag == der::OID && curve.value == OID_P256 && p256::is_valid_key(key))
                .then_some(PublicKey::P256(key))
        }
        _ => None,
    })
}

impl<'a> Certificate<'a> {
    pub fn parse(certificate: &'a [u8]) -> Result<Self, X509Error> {
        let outer = der::single(certificate, der::SEQUENCE)?;
        let mut reader = outer.reader();
        let tbs = reader.expect(der::SEQUENCE)?;
        let outer_algorithm = reader.expect(der::SEQUENCE)?;
        let signature = der::whole_bytes(&reader.expect(der::BIT_STRING)?)?;
        reader.finish()?;

        let mut fields = tbs.reader();
        let version = match fields.optional(der::context_constructed(0))? {
            Some(version) => der::small_unsigned(&der::single(version.value, der::INTEGER)?)?,
            None => 0,
        };
        let serial = fields.expect(der::INTEGER)?;
        if serial.value.is_empty() || serial.value.len() > 21 {
            return Err(X509Error::Malformed);
        }
        let inner_algorithm = fields.expect(der::SEQUENCE)?;
        // RFC 5280 §4.1.1.2: the two have to be the same, or what's signed could say something else.
        if inner_algorithm.whole != outer_algorithm.whole {
            return Err(X509Error::Malformed);
        }
        let signature_algorithm = algorithm(&outer_algorithm)?;
        let issuer = fields.expect(der::SEQUENCE)?;
        let mut validity = fields.expect(der::SEQUENCE)?.reader();
        let not_before = der::time(&validity.read()?)?;
        let not_after = der::time(&validity.read()?)?;
        validity.finish()?;
        let subject = fields.expect(der::SEQUENCE)?;
        let public_key = public_key(&fields.expect(der::SEQUENCE)?)?;
        fields.optional(der::context_primitive(1))?;
        fields.optional(der::context_primitive(2))?;

        let mut certificate = Certificate {
            tbs: tbs.whole,
            signature_algorithm,
            signature,
            issuer: issuer.whole,
            subject: subject.whole,
            not_before,
            not_after,
            public_key,
            is_ca: false,
            path_length: None,
            key_usage: None,
            server_auth: true,
            alt_names: None,
        };
        if let Some(extensions) = fields.optional(der::context_constructed(3))? {
            if version != 2 {
                return Err(X509Error::Malformed);
            }
            certificate.extensions(der::single(extensions.value, der::SEQUENCE)?)?;
        }
        fields.finish()?;
        Ok(certificate)
    }

    fn extensions(&mut self, list: Element<'a>) -> Result<(), X509Error> {
        let mut list = list.reader();
        if list.is_empty() {
            return Err(X509Error::Malformed);
        }
        let mut seen = [false; 4];
        while !list.is_empty() {
            let mut extension = list.expect(der::SEQUENCE)?.reader();
            let oid = extension.expect(der::OID)?;
            let critical = match extension.optional(der::BOOLEAN)? {
                Some(flag) => der::boolean(&flag)?,
                None => false,
            };
            let value = extension.expect(der::OCTET_STRING)?.value;
            extension.finish()?;
            let which = [
                OID_BASIC_CONSTRAINTS,
                OID_KEY_USAGE,
                OID_SUBJECT_ALT_NAME,
                OID_EXT_KEY_USAGE,
            ]
            .iter()
            .position(|known| *known == oid.value);
            let Some(which) = which else {
                if critical {
                    return Err(X509Error::UnknownCritical);
                }
                continue;
            };
            // RFC 5280 §4.2: each at most once.
            if core::mem::replace(&mut seen[which], true) {
                return Err(X509Error::Malformed);
            }
            match which {
                0 => {
                    let mut constraints = der::single(value, der::SEQUENCE)?.reader();
                    if let Some(ca) = constraints.optional(der::BOOLEAN)? {
                        self.is_ca = der::boolean(&ca)?;
                    }
                    if let Some(length) = constraints.optional(der::INTEGER)? {
                        self.path_length = Some(der::small_unsigned(&length)?);
                    }
                    constraints.finish()?;
                }
                1 => self.key_usage = Some(der::flags(&der::single(value, der::BIT_STRING)?)?),
                2 => self.alt_names = Some(der::single(value, der::SEQUENCE)?.value),
                _ => {
                    let mut usages = der::single(value, der::SEQUENCE)?.reader();
                    self.server_auth = false;
                    while !usages.is_empty() {
                        let usage = usages.expect(der::OID)?;
                        self.server_auth |= usage.value == OID_SERVER_AUTH || usage.value == OID_ANY_EXT_KEY_USAGE;
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `now`, in seconds since 1970, is within its validity.
    pub fn check_time(&self, now: i64) -> Result<(), X509Error> {
        if now < self.not_before {
            Err(X509Error::NotYetValid)
        } else if now > self.not_after {
            Err(X509Error::Expired)
        } else {
            Ok(())
        }
    }

    /// Whether `issuer` signed this.
    pub fn check_signed_by(&self, issuer: &PublicKey<'_>) -> Result<(), X509Error> {
        issuer.verify(self.signature_algorithm, self.tbs, self.signature)
    }

    /// Whether this is for `name`: a DNS name, or an IPv4 or IPv6 address written as text.
    pub fn check_name(&self, name: &str) -> Result<(), X509Error> {
        let mut names = Reader::new(self.alt_names.ok_or(X509Error::WrongName)?);
        let mut address = [0; 16];
        let address = parse_address(name, &mut address);
        while !names.is_empty() {
            let entry = names.read()?;
            let found = match (entry.tag, address) {
                (0x82, None) => dns_name_matches(entry.value, name.as_bytes()),
                (0x87, Some(address)) => entry.value == address,
                _ => false,
            };
            if found {
                return Ok(());
            }
        }
        Err(X509Error::WrongName)
    }
}

/// RFC 6125 §6.4: letters compared without case, and `*` standing for one whole label, leftmost, and never
/// for a whole public suffix such as `*.com`.
fn dns_name_matches(pattern: &[u8], name: &[u8]) -> bool {
    let name = name.strip_suffix(b".").unwrap_or(name);
    if pattern.is_empty() || name.is_empty() || !pattern.is_ascii() {
        return false;
    }
    match pattern.strip_prefix(b"*.") {
        Some(rest) => {
            let Some(dot) = name.iter().position(|byte| *byte == b'.') else {
                return false;
            };
            let first = &name[..dot];
            !first.is_empty() && rest.contains(&b'.') && rest.eq_ignore_ascii_case(&name[dot + 1..])
        }
        None => !pattern.contains(&b'*') && pattern.eq_ignore_ascii_case(name),
    }
}

fn parse_address<'a>(name: &str, out: &'a mut [u8; 16]) -> Option<&'a [u8]> {
    match name.parse::<core::net::IpAddr>().ok()? {
        core::net::IpAddr::V4(v4) => {
            out[..4].copy_from_slice(&v4.octets());
            Some(&out[..4])
        }
        core::net::IpAddr::V6(v6) => {
            *out = v6.octets();
            Some(&out[..])
        }
    }
}

/// A private key, as a server's credential has it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrivateKey {
    /// The 32-byte seed.
    Ed25519([u8; 32]),
    /// The 32-byte scalar.
    P256([u8; 32]),
}

impl core::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            PrivateKey::Ed25519(_) => "PrivateKey::Ed25519",
            PrivateKey::P256(_) => "PrivateKey::P256",
        })
    }
}

/// SEC 1's ECPrivateKey (RFC 5915), whose curve, if it says, has to be P-256.
fn ec_private_key(element: &Element<'_>) -> Result<PrivateKey, X509Error> {
    let mut reader = element.reader();
    if der::small_unsigned(&reader.expect(der::INTEGER)?)? != 1 {
        return Err(X509Error::Unsupported);
    }
    let scalar = reader.expect(der::OCTET_STRING)?;
    if let Some(parameters) = reader.optional(der::context_constructed(0))? {
        let curve = der::single(parameters.value, der::OID)?;
        if curve.value != OID_P256 {
            return Err(X509Error::Unsupported);
        }
    }
    let _public = reader.optional(der::context_constructed(1))?;
    reader.finish()?;
    Ok(PrivateKey::P256(
        scalar.value.try_into().map_err(|_| X509Error::Malformed)?,
    ))
}

/// A private key in DER: PKCS #8's PrivateKeyInfo (RFC 5208, RFC 8410) of an Ed25519 or a P-256 key, as
/// `openssl genpkey` and `openssl pkey -outform DER` write them, or SEC 1's ECPrivateKey of a P-256 key, as
/// `openssl ec -outform DER` does. Anything else, RSA included, is `Unsupported`.
pub fn private_key(data: &[u8]) -> Result<PrivateKey, X509Error> {
    let outer = der::single(data, der::SEQUENCE)?;
    let mut reader = outer.reader();
    let version = reader.expect(der::INTEGER)?;
    if der::small_unsigned(&version)? == 1 && reader.peek_tag() == Some(der::OCTET_STRING) {
        return ec_private_key(&outer);
    }
    let algorithm = reader.expect(der::SEQUENCE)?;
    let key = reader.expect(der::OCTET_STRING)?;
    // Attributes and, in version 2, the public key, which say nothing needed here.
    let _attributes = reader.optional(der::context_constructed(0))?;
    let _public = reader.optional(der::context_primitive(1))?;
    reader.finish()?;
    let mut algorithm = algorithm.reader();
    let oid = algorithm.expect(der::OID)?;
    match oid.value {
        OID_ED25519 => {
            algorithm.finish()?;
            let seed = der::single(key.value, der::OCTET_STRING)?;
            Ok(PrivateKey::Ed25519(
                seed.value.try_into().map_err(|_| X509Error::Malformed)?,
            ))
        }
        OID_EC_PUBLIC_KEY => {
            let curve = algorithm.expect(der::OID)?;
            algorithm.finish()?;
            if curve.value != OID_P256 {
                return Err(X509Error::Unsupported);
            }
            ec_private_key(&der::single(key.value, der::SEQUENCE)?)
        }
        _ => Err(X509Error::Unsupported),
    }
}

/// What a chain's checked against.
#[derive(Clone, Copy, Debug)]
pub struct Trust<'a> {
    /// The certificates trusted to issue, each DER. Only their subjects, keys and validity matter.
    pub anchors: &'a [&'a [u8]],
    /// Seconds since 1970, or `None` to check no validity at all.
    pub now: Option<i64>,
}

/// Checks a server's chain, leaf first, for `name`, and returns the leaf's key. Certificates the server
/// sent that aren't needed to reach an anchor are allowed, as TLS 1.3 says they are, but not more than
/// `MAX_CHAIN` in all.
pub fn verify_chain<'a>(chain: &[&'a [u8]], name: &str, trust: &Trust<'_>) -> Result<PublicKey<'a>, X509Error> {
    if chain.is_empty() {
        return Err(X509Error::Malformed);
    }
    if chain.len() > MAX_CHAIN {
        return Err(X509Error::TooLong);
    }
    let leaf = Certificate::parse(chain[0])?;
    leaf.check_name(name)?;
    let leaf_key = leaf.public_key.ok_or(X509Error::Unsupported)?;
    if leaf.key_usage.is_some_and(|usage| usage & DIGITAL_SIGNATURE == 0) || !leaf.server_auth {
        return Err(X509Error::BadUsage);
    }

    let mut current = leaf;
    // `below` is how many CA certificates come between the issuer being looked for and the leaf, which
    // its path length limits.
    for below in 0..=MAX_CHAIN as u32 {
        if let Some(now) = trust.now {
            current.check_time(now)?;
        }
        // A trust anchor for it ends the chain, whatever else the server sent.
        for anchor in trust.anchors {
            let anchor = Certificate::parse(anchor)?;
            if anchor.subject == current.issuer
                && let Some(key) = anchor.public_key
                && current.check_signed_by(&key).is_ok()
            {
                if let Some(now) = trust.now {
                    anchor.check_time(now)?;
                }
                return Ok(leaf_key);
            }
        }
        let mut next = None;
        for candidate in &chain[1..] {
            let candidate = Certificate::parse(candidate)?;
            if candidate.subject == current.issuer {
                next = Some(candidate);
                break;
            }
        }
        let issuer = next.ok_or(X509Error::UnknownIssuer)?;
        // Self-signed, and no anchor: it can only lead back to itself.
        if issuer.tbs == current.tbs {
            return Err(X509Error::UnknownIssuer);
        }
        if !issuer.is_ca || issuer.key_usage.is_some_and(|usage| usage & KEY_CERT_SIGN == 0) {
            return Err(X509Error::NotACa);
        }
        if issuer.path_length.is_some_and(|most| below > most) {
            return Err(X509Error::NotACa);
        }
        current.check_signed_by(&issuer.public_key.ok_or(X509Error::Unsupported)?)?;
        current = issuer;
    }
    Err(X509Error::TooLong)
}

#[cfg(test)]
mod tests;
