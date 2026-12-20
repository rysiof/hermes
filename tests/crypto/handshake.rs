//! What a TLS 1.3 handshake costs on a board with no network: the client and the server here, in memory,
//! with fixed randoms in place of the CSPRNG, as this measures and proves nothing about randomness. Each
//! side's work is timed apart. Run with `-icount shift=0`, QEMU's clock counts instructions, a nanosecond
//! each, so what's printed is millions of instructions, which on an M3 is close to millions of cycles.
//!
//! Then the same with a P-256 chain on the client's side, which is what most servers would have: only its
//! verifications. Then TLS 1.2 (DESIGN.md §7.69): ECDHE_ECDSA with each of the server's keys, and a PSK,
//! with the stack all of it took, two connections in one thread.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec;
use hermes::crypto::ed25519::SigningKey;
use hermes::println;
use hermes_crypto::tls::{
    Buffers, CipherSuite, ClientConfig, Connection, DEFAULT_SUITES, MAX_RECORD, Psk, ServerConfig, ServerKey,
};
use hermes_test_certs::{ANCHORS, INTER_P256, SERVER_ED25519, SERVER_ED25519_SEED, SERVER_P256, SERVER_P256_SCALAR};

type Tls<'a> = Connection<'a, Box<[u8]>>;

fn buffers() -> Buffers<Box<[u8]>> {
    Buffers {
        rx: vec![0; MAX_RECORD].into_boxed_slice(),
        tx: vec![0; 4096].into_boxed_slice(),
        hs: vec![0; 4096].into_boxed_slice(),
    }
}

/// Moves what `from` has to `to`, and says how long `to` took over it, in microseconds.
fn deliver(from: &mut Tls<'_>, to: &mut Tls<'_>) -> u64 {
    let watch = hermes::timing::Stopwatch::start();
    while !from.outgoing().is_empty() {
        let taken = to.receive(from.outgoing()).unwrap();
        from.sent(taken);
    }
    watch.nanoseconds() / 1000
}

hermes::ktest! {
    fn a_handshake_and_a_kilobyte_each_way() {
        let key = SigningKey::from_seed(SERVER_ED25519_SEED);
        for suite in DEFAULT_SUITES {
            let mut config = ClientConfig::new("peer.test", ANCHORS);
            config.cipher_suites = core::slice::from_ref(suite);
            let server_config = ServerConfig {
                certificate_chain: &[SERVER_ED25519],
                key: Some(hermes_crypto::tls::ServerKey::Ed25519(&key)),
                psks: &[],
                alpn: &[],
                cipher_suites: DEFAULT_SUITES,
            };
            let millis = hermes::time::uptime_millis();
            let watch = hermes::timing::Stopwatch::start();
            let mut client = Tls::client(config, [1; 64], buffers()).unwrap();
            let hello = watch.nanoseconds() / 1000;
            let mut server = Tls::server(server_config, [2; 64], buffers());
            let server_flight = deliver(&mut client, &mut server);
            let client_finish = deliver(&mut server, &mut client);
            let server_finish = deliver(&mut client, &mut server);
            assert!(client.is_connected() && server.is_connected());
            let total = hermes::time::uptime_millis() - millis;
            println!(
                "tls: {suite:?}: client {} us (hello {hello}, the rest {client_finish}), server {} us, {total} ms in all",
                hello + client_finish,
                server_flight + server_finish,
            );
            let data = [0x5a; 1024];
            let mut back = [0; 1024];
            let watch = hermes::timing::Stopwatch::start();
            assert_eq!(client.write(&data), Ok(1024));
            deliver(&mut client, &mut server);
            assert_eq!(server.read(&mut back), Ok(1024));
            assert_eq!(server.write(&back), Ok(1024));
            deliver(&mut server, &mut client);
            assert_eq!(client.read(&mut back), Ok(1024));
            println!("tls: {suite:?}: a kilobyte each way, {} us", watch.nanoseconds() / 1000);
        }
    }

    fn what_a_p256_chain_adds() {
        // Two signatures of the chain, and the server's CertificateVerify.
        let (message, signature) = hermes_crypto::kat::vectors::RFC6979_P256[0];
        let watch = hermes::timing::Stopwatch::start();
        for _ in 0..3 {
            hermes::crypto::p256::verify_sha256(
                hermes_crypto::kat::vectors::RFC6979_P256_PUBLIC,
                message,
                signature,
                hermes::crypto::p256::Encoding::Fixed,
            )
            .unwrap();
        }
        println!("tls: three P-256 verifications, {} us", watch.nanoseconds() / 1000);
    }

    fn tls12_handshakes() {
        let ed25519 = SigningKey::from_seed(SERVER_ED25519_SEED);
        let p256 = hermes::crypto::p256::SigningKey::from_secret(SERVER_P256_SCALAR).unwrap();
        let psk = Psk { identity: b"hermes", key: &[0x11; 16] };
        let ed25519_chain: &[&[u8]] = &[SERVER_ED25519];
        let p256_chain: &[&[u8]] = &[SERVER_P256, INTER_P256];
        for (what, suite, key, chain) in [
            ("Ed25519, X25519", CipherSuite::EcdheEcdsaAes128GcmSha256, Some(ServerKey::Ed25519(&ed25519)), ed25519_chain),
            ("P-256 chain, X25519", CipherSuite::EcdheEcdsaAes128GcmSha256, Some(ServerKey::P256(&p256)), p256_chain),
            ("PSK", CipherSuite::PskAes128Ccm8, None, &[][..]),
        ] {
            let mut config = ClientConfig::new("peer.test", ANCHORS);
            config.cipher_suites = core::slice::from_ref(&suite);
            config.psk = Some(psk);
            let server_config = ServerConfig {
                certificate_chain: chain,
                key,
                psks: core::slice::from_ref(&psk),
                alpn: &[],
                cipher_suites: core::slice::from_ref(&suite),
            };
            let watch = hermes::timing::Stopwatch::start();
            let mut client = Tls::client(config, [1; 64], buffers()).unwrap();
            let hello = watch.nanoseconds() / 1000;
            let mut server = Tls::server(server_config, [2; 64], buffers());
            let server_flight = deliver(&mut client, &mut server);
            let client_flight = deliver(&mut server, &mut client);
            let server_finish = deliver(&mut client, &mut server);
            let client_finish = deliver(&mut server, &mut client);
            assert!(client.is_connected() && server.is_connected(), "{:?} {:?}", client.error(), server.error());
            println!(
                "tls12: {what}: client {} us, server {} us",
                hello + client_flight + client_finish,
                server_flight + server_finish,
            );
        }
        if let Some(unused) = hermes::thread::stack_unused(hermes::thread::current()) {
            println!("tls: of {} bytes of stack, {unused} never used", hermes_config::MAIN_STACK_SIZE);
        }
    }
}

hermes::ktest_main!("crypto_handshake");
