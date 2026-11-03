//! Signed modules: one signed at build time with the development key loads, and the same image changed in
//! any way doesn't, nor one signed with another key. With CONFIG_MODULE_SIG_FORCE, one with no signature
//! is refused too; without, it loads.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::crypto::ed25519::SigningKey;
use hermes::loader::{self, LoadError};
use hermes::thread::ThreadEnd;
use hermes_crypto::module_sig;

const FORCE: bool = cfg!(CONFIG_MODULE_SIG_FORCE);

fn signed() -> &'static [u8] {
    loader::embedded("hello").expect("hello isn't embedded")
}

fn unsigned() -> &'static [u8] {
    module_sig::split(signed()).expect("hello was signed").0
}

fn runs(image: &[u8]) {
    let module = loader::load(image).unwrap();
    assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(7)));
    loader::unload(module).unwrap();
}

hermes::ktest! {
    fn a_module_signed_with_the_key_loads_and_runs() {
        runs(signed());
    }

    fn one_with_no_signature_is_refused_if_it_must_have_one() {
        if FORCE {
            assert_eq!(loader::load(unsigned()), Err(LoadError::Unsigned));
        } else {
            runs(unsigned());
        }
    }

    fn one_signed_with_another_key_is_refused() {
        let image = unsigned();
        let trailer = module_sig::trailer(image, &SigningKey::from_seed(&[7; 32]));
        let other: Vec<u8> = [image, &trailer].concat();
        assert_eq!(loader::load(&other), Err(LoadError::BadSignature));
    }

    // Through the image every so often, and every byte of the trailer, as each is a different kind of
    // mistake: the length, the version, the magic, the signature itself. A changed magic is no signature.
    fn a_byte_changed_anywhere_is_refused() {
        let image = signed();
        let trailer_at = image.len() - module_sig::TRAILER;
        let mut copy = image.to_vec();
        let mut tried = 0;
        for at in (0..trailer_at).step_by(97).chain(trailer_at..image.len()) {
            copy[at] ^= 0x01;
            let magic = at >= image.len() - module_sig::MAGIC.len();
            match loader::load(&copy) {
                Err(LoadError::BadSignature) => {}
                Err(LoadError::Unsigned) if magic && FORCE => {}
                // With no magic it's an unsigned image with some junk after it, which a lax kernel takes.
                Ok(module) if magic && !FORCE => {
                    loader::wait(module);
                    loader::unload(module).unwrap();
                }
                other => panic!("byte {at} of {}: {other:?}", image.len()),
            }
            copy[at] ^= 0x01;
            tried += 1;
        }
        assert!(tried > 100, "only {tried}");
    }

    fn a_trailer_cut_from_one_image_and_put_on_another_is_refused() {
        let image = unsigned();
        let mut longer = image.to_vec();
        longer.push(0);
        let trailer = &signed()[image.len()..];
        let spliced: Vec<u8> = [&longer[..], trailer].concat();
        assert_eq!(loader::load(&spliced), Err(LoadError::BadSignature));
    }
}

hermes::ktest_main!("loader_signed");
