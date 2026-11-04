//! The services through `dispatch`, as the Secure image calls them, on the host.

extern crate std;

use super::*;
use crate::abi::{alg, key_type, lifetime, usage};
use hermes_crypto::kat::vectors;
use std::boxed::Box;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

#[derive(Clone)]
struct Ram(Rc<RefCell<Vec<u8>>>);

impl ps::Medium for Ram {
    fn size(&self) -> usize {
        self.0.borrow().len()
    }
    fn read(&self, offset: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.0.borrow()[offset..offset + out.len()]);
    }
    fn write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut()[offset..offset + data.len()].copy_from_slice(data);
    }
}

const ALL: Partitions = Partitions {
    crypto: true,
    its: true,
    ps: true,
    attestation: true,
};

fn services(image: &'static mut its::Image) -> Services<'static, Ram> {
    Services::new(
        &[9; 48],
        ALL,
        Some(image),
        Some(Ram(Rc::new(RefCell::new(vec![0; 0x4000])))),
    )
}

fn image() -> &'static mut its::Image {
    Box::leak(Box::new(its::Image::zeroed()))
}

fn call<M: ps::Medium>(
    s: &mut Services<M>,
    service: Service,
    function: u8,
    ins: &[&[u8]],
    outs: &mut [&mut [u8]],
) -> Result<Written, Status> {
    let control = Control {
        service: service as u8,
        function,
        ins: ins.len(),
        outs: outs.len(),
    };
    s.dispatch(abi::NONSECURE_CLIENT_ID, control, ins, outs)
}

fn import<M: ps::Medium>(s: &mut Services<M>, attributes: KeyAttributes, data: &[u8]) -> Result<u32, Status> {
    let mut id = [0; 4];
    call(
        s,
        Service::Crypto,
        crypto_fn::IMPORT_KEY,
        &[&attributes.to_bytes(), data],
        &mut [&mut id],
    )?;
    Ok(u32::from_le_bytes(id))
}

fn p256_pair(usage: u32, lifetime: u32, id: u32) -> KeyAttributes {
    KeyAttributes {
        key_type: key_type::ECC_KEY_PAIR_SECP_R1,
        bits: 256,
        lifetime,
        usage,
        alg: alg::DETERMINISTIC_ECDSA_SHA_256,
        id,
    }
}

#[test]
fn a_p256_key_signs_as_rfc_6979_says_and_is_never_exported() {
    let mut s = services(image());
    let id = import(
        &mut s,
        p256_pair(usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE, lifetime::VOLATILE, 0),
        vectors::RFC6979_P256_SECRET,
    )
    .unwrap();
    assert!(id >= abi::key_id::VENDOR_MIN);
    let mut out = [0; 128];
    let op = Operation {
        key: id,
        alg: alg::DETERMINISTIC_ECDSA_SHA_256,
    }
    .to_bytes();
    let (message, expected) = vectors::RFC6979_P256[0];
    let written = call(
        &mut s,
        Service::Crypto,
        crypto_fn::SIGN_MESSAGE,
        &[&op, message],
        &mut [&mut out],
    )
    .unwrap();
    assert_eq!(&out[..written[0]], expected);
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::VERIFY_MESSAGE,
        &[&op, message, expected],
        &mut [],
    )
    .unwrap();
    let mut bad = expected.to_vec();
    bad[10] ^= 1;
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::VERIFY_MESSAGE,
            &[&op, message, &bad],
            &mut []
        ),
        Err(Status::INVALID_SIGNATURE)
    );
    let ident = id.to_le_bytes();
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::EXPORT_KEY,
            &[&ident],
            &mut [&mut out]
        ),
        Err(Status::NOT_PERMITTED)
    );
    let written = call(
        &mut s,
        Service::Crypto,
        crypto_fn::EXPORT_PUBLIC_KEY,
        &[&ident],
        &mut [&mut out],
    )
    .unwrap();
    assert_eq!(&out[..written[0]], vectors::RFC6979_P256_PUBLIC);
    // Its policy: no hashes, and nothing exportable.
    let digest = hermes_crypto::hash::sha256(message);
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::SIGN_HASH,
            &[&op, &digest],
            &mut [&mut out]
        ),
        Err(Status::NOT_PERMITTED)
    );
    assert_eq!(
        import(
            &mut s,
            p256_pair(usage::EXPORT | usage::SIGN_MESSAGE, lifetime::VOLATILE, 0),
            vectors::RFC6979_P256_SECRET
        ),
        Err(Status::NOT_PERMITTED)
    );
    call(&mut s, Service::Crypto, crypto_fn::DESTROY_KEY, &[&ident], &mut []).unwrap();
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::SIGN_MESSAGE,
            &[&op, message],
            &mut [&mut out]
        ),
        Err(Status::INVALID_HANDLE)
    );
}

#[test]
fn ed25519_signs_as_rfc_8032_says() {
    let mut s = services(image());
    let case = &vectors::RFC8032[1];
    let attributes = KeyAttributes {
        key_type: key_type::ECC_KEY_PAIR_TWISTED_EDWARDS,
        bits: 255,
        lifetime: lifetime::VOLATILE,
        usage: usage::SIGN_MESSAGE | usage::VERIFY_MESSAGE,
        alg: alg::PURE_EDDSA,
        id: 0,
    };
    let id = import(&mut s, attributes, case.secret).unwrap();
    let op = Operation {
        key: id,
        alg: alg::PURE_EDDSA,
    }
    .to_bytes();
    let mut out = [0; 64];
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::SIGN_MESSAGE,
        &[&op, case.message],
        &mut [&mut out],
    )
    .unwrap();
    assert_eq!(&out[..], case.signature);
    let written = call(
        &mut s,
        Service::Crypto,
        crypto_fn::EXPORT_PUBLIC_KEY,
        &[&id.to_le_bytes()],
        &mut [&mut out],
    )
    .unwrap();
    assert_eq!(&out[..written[0]], case.public);
}

#[test]
fn persistent_keys_outlive_the_services_and_volatile_ones_do_not() {
    let mut s = services(image());
    let generated = KeyAttributes {
        id: 0x100,
        ..p256_pair(usage::SIGN_HASH | usage::VERIFY_HASH, lifetime::PERSISTENT, 0)
    };
    let mut id = [0; 4];
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::GENERATE_KEY,
        &[&generated.to_bytes()],
        &mut [&mut id],
    )
    .unwrap();
    assert_eq!(u32::from_le_bytes(id), 0x100);
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::GENERATE_KEY,
            &[&generated.to_bytes()],
            &mut [&mut id]
        ),
        Err(Status::ALREADY_EXISTS)
    );
    let volatile = import(
        &mut s,
        p256_pair(usage::SIGN_HASH, lifetime::VOLATILE, 0),
        vectors::RFC6979_P256_SECRET,
    )
    .unwrap();
    let mut public = [0; 65];
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::EXPORT_PUBLIC_KEY,
        &[&0x100u32.to_le_bytes()],
        &mut [&mut public],
    )
    .unwrap();
    // As at a reset: the services start again on the same store.
    let mut s = services(s.into_its_image().unwrap());
    assert_eq!(s.its_opened(), Some(its::Opened::Kept(1)));
    let digest = [7; 32];
    let op = Operation {
        key: 0x100,
        alg: alg::DETERMINISTIC_ECDSA_SHA_256,
    }
    .to_bytes();
    let mut signature = [0; 64];
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::SIGN_HASH,
        &[&op, &digest],
        &mut [&mut signature],
    )
    .unwrap();
    hermes_crypto::p256::verify_digest(&public, &digest, &signature, hermes_crypto::p256::Encoding::Fixed).unwrap();
    let mut attributes = [0; KeyAttributes::BYTES];
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::GET_KEY_ATTRIBUTES,
        &[&0x100u32.to_le_bytes()],
        &mut [&mut attributes],
    )
    .unwrap();
    assert_eq!(
        KeyAttributes::from_bytes(&attributes).unwrap().lifetime,
        lifetime::PERSISTENT
    );
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::GET_KEY_ATTRIBUTES,
            &[&volatile.to_le_bytes()],
            &mut [&mut attributes]
        ),
        Err(Status::INVALID_HANDLE)
    );
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::DESTROY_KEY,
        &[&0x100u32.to_le_bytes()],
        &mut [],
    )
    .unwrap();
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::SIGN_HASH,
            &[&op, &digest],
            &mut [&mut signature]
        ),
        Err(Status::INVALID_HANDLE)
    );
}

#[test]
fn aead_round_trips_and_refuses_what_was_changed() {
    let mut s = services(image());
    for (key_type, alg, len) in [
        (key_type::AES, alg::GCM, 16),
        (key_type::AES, alg::GCM, 32),
        (key_type::CHACHA20, alg::CHACHA20_POLY1305, 32),
    ] {
        let attributes = KeyAttributes {
            key_type,
            bits: 0,
            lifetime: lifetime::VOLATILE,
            usage: usage::ENCRYPT | usage::DECRYPT,
            alg,
            id: 0,
        };
        let id = import(&mut s, attributes, &[5; 32][..len]).unwrap();
        let op = Operation { key: id, alg }.to_bytes();
        let nonce = [1; 12];
        let mut sealed = [0; 64];
        let written = call(
            &mut s,
            Service::Crypto,
            crypto_fn::AEAD_ENCRYPT,
            &[&op, &nonce, b"ad", b"plaintext"],
            &mut [&mut sealed],
        )
        .unwrap();
        assert_eq!(written[0], 9 + 16);
        let mut plain = [0; 64];
        let written = call(
            &mut s,
            Service::Crypto,
            crypto_fn::AEAD_DECRYPT,
            &[&op, &nonce, b"ad", &sealed[..25]],
            &mut [&mut plain],
        )
        .unwrap();
        assert_eq!(&plain[..written[0]], b"plaintext");
        sealed[3] ^= 1;
        assert_eq!(
            call(
                &mut s,
                Service::Crypto,
                crypto_fn::AEAD_DECRYPT,
                &[&op, &nonce, b"ad", &sealed[..25]],
                &mut [&mut plain]
            ),
            Err(Status::INVALID_SIGNATURE)
        );
    }
}

#[test]
fn hashes_random_and_malformed_calls() {
    let mut s = services(image());
    let mut out = [0; 64];
    let op = Operation {
        key: 0,
        alg: alg::SHA_256,
    }
    .to_bytes();
    call(
        &mut s,
        Service::Crypto,
        crypto_fn::HASH_COMPUTE,
        &[&op, b"abc"],
        &mut [&mut out],
    )
    .unwrap();
    assert_eq!(out[..4], [0xba, 0x78, 0x16, 0xbf]);
    let mut a = [0; 32];
    let mut b = [0; 32];
    call(&mut s, Service::Crypto, crypto_fn::GENERATE_RANDOM, &[], &mut [&mut a]).unwrap();
    call(&mut s, Service::Crypto, crypto_fn::GENERATE_RANDOM, &[], &mut [&mut b]).unwrap();
    assert_ne!(a, b);
    assert_eq!(
        call(
            &mut s,
            Service::Crypto,
            crypto_fn::HASH_COMPUTE,
            &[&op],
            &mut [&mut out]
        ),
        Err(Status::PROGRAMMER_ERROR)
    );
    let mut services = Services::<Ram>::new(&[9; 48], Partitions { crypto: false, ..ALL }, Some(image()), None);
    assert_eq!(
        call(
            &mut services,
            Service::Crypto,
            crypto_fn::GENERATE_RANDOM,
            &[],
            &mut [&mut a]
        ),
        Err(Status::CONNECTION_REFUSED)
    );
    assert_eq!(
        call(
            &mut services,
            Service::ProtectedStorage,
            storage_fn::GET,
            &[&[0; 12]],
            &mut [&mut a]
        ),
        Err(Status::CONNECTION_REFUSED)
    );
}

#[test]
fn storage_through_dispatch() {
    let mut s = services(image());
    for service in [Service::InternalTrustedStorage, Service::ProtectedStorage] {
        let set = StorageHeader { uid: 42, word: 0 }.to_bytes();
        call(&mut s, service, storage_fn::SET, &[&set, b"stored"], &mut []).unwrap();
        let mut out = [0; 16];
        let written = call(&mut s, service, storage_fn::GET, &[&set], &mut [&mut out]).unwrap();
        assert_eq!(&out[..written[0]], b"stored");
        let mut info = [0; 12];
        call(&mut s, service, storage_fn::GET_INFO, &[&set], &mut [&mut info]).unwrap();
        assert_eq!(abi::StorageInfo::from_bytes(&info).unwrap().size, 6);
        call(&mut s, service, storage_fn::REMOVE, &[&set], &mut []).unwrap();
        assert_eq!(
            call(&mut s, service, storage_fn::GET, &[&set], &mut [&mut out]),
            Err(Status::DOES_NOT_EXIST)
        );
    }
}
