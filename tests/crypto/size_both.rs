//! An image with a TLS client and server, to see what the server adds to `size_client`.
#![no_std]
#![no_main]

include!("size_common.rs");

fn entry() {
    client::<true>();
    let key = hermes::crypto::ed25519::SigningKey::from_seed(hermes_test_certs::SERVER_ED25519_SEED);
    let config = hermes_crypto::tls::ServerConfig {
        certificate_chain: &[hermes_test_certs::SERVER_ED25519],
        key: Some(hermes_crypto::tls::ServerKey::Ed25519(&key)),
        psks: &[],
        alpn: &[],
        cipher_suites: hermes_crypto::tls::DEFAULT_SUITES,
    };
    reach(&mut Connection::server(
        config,
        core::hint::black_box([2; 64]),
        buffers(),
    ));
    hermes::exit(hermes::ExitCode::Success);
}

hermes::main!(entry);
