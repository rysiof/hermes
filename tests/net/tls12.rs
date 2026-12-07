//! TLS 1.2 against OpenSSL, through QEMU's slirp: Python's ssl module in `tools/net_peer` as the server, of
//! 1.2 alone, of PSKs, and of both versions, for the image's client; then as the client of the image's
//! server, configured from `tls_credentials`' tags. What OpenSSL says it agreed on is asked of it after
//! each, so each end's view is checked by the other's. See DESIGN.md §7.69.
#![no_std]
#![no_main]

use hermes::net::socket::TcpListener;
use hermes::net::tls::{
    Alert, BOTH_VERSIONS, CipherSuite, ClientConfig, PSK_SUITES, Psk, TLS12_SUITES, TlsError, TlsStream,
    TlsStreamError, Version, X509Error,
};
use hermes::net::tls_credentials::{self, CredentialError, CredentialType, Credentials};
use hermes::println;
use hermes::sync::Semaphore;

include!("common.rs");

use hermes_test_certs::{ANCHORS, CA_ED25519, CA_P256, INTER_P256, SERVER_P256, SERVER_P256_KEY};
const PSK_KEY: [u8; 16] = [0x11; 16];
static PSK: Psk<'static> = Psk {
    identity: b"hermes",
    key: &PSK_KEY,
};

/// One of the peer's TLS services, by `tls-ports`.
fn tls_service(name: &str) -> SocketAddr {
    let mut answer = [0; 512];
    let line = ask("tls-ports", &mut answer);
    for pair in line.split(' ') {
        let (service, port) = pair.split_once('=').unwrap();
        if service == name {
            return SocketAddr::new(HOST, port.parse().unwrap());
        }
    }
    panic!("no TLS service called {name}");
}

/// What OpenSSL says its side of `service`'s last handshake agreed on.
fn openssl_agreed(service: &str) -> &'static str {
    static mut ANSWER: [u8; 128] = [0; 128];
    // SAFETY: cases run one at a time, and this is the only user.
    let answer = unsafe { &mut *(&raw mut ANSWER) };
    let mut question = [0; 64];
    ask(format_into(&mut question, format_args!("tls-last {service}")), answer)
}

fn config(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", ANCHORS);
    config.cipher_suites = suites;
    config
}

/// OpenSSL's name for a suite of 1.2's.
fn openssl_name(suite: CipherSuite) -> &'static str {
    match suite {
        CipherSuite::EcdheEcdsaAes128GcmSha256 => "ECDHE-ECDSA-AES128-GCM-SHA256",
        CipherSuite::EcdheEcdsaAes256GcmSha384 => "ECDHE-ECDSA-AES256-GCM-SHA384",
        CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256 => "ECDHE-ECDSA-CHACHA20-POLY1305",
        CipherSuite::EcdheEcdsaAes128Ccm8 => "ECDHE-ECDSA-AES128-CCM8",
        CipherSuite::PskAes128GcmSha256 => "PSK-AES128-GCM-SHA256",
        CipherSuite::PskAes128Ccm8 => "PSK-AES128-CCM8",
        _ => unreachable!(),
    }
}

/// Sends a stream both ends can work out, has it echoed, and checks it all came back.
fn echo(stream: &mut TlsStream<'_>, length: usize, seed: u32) {
    static mut OUT: [u8; 20000] = [0; 20000];
    static mut BACK: [u8; 20000] = [0; 20000];
    // SAFETY: as in `openssl_agreed`.
    let (out, back) = unsafe { (&mut *(&raw mut OUT), &mut *(&raw mut BACK)) };
    Stream::new(seed).fill(&mut out[..length]);
    stream.write_all(&out[..length], LONG).unwrap();
    let mut got = 0;
    while got < length {
        let count = stream.read(&mut back[got..length], LONG).unwrap();
        assert_ne!(count, 0, "the echo ended after {got} of {length}");
        got += count;
    }
    assert!(out[..length] == back[..length], "the echo came back different");
}

/// Connects to `service` with `config`, echoes, closes, and says what OpenSSL agreed on.
fn round_trip(service: &str, config: ClientConfig<'_>, length: usize) -> (Version, CipherSuite, &'static str) {
    let mut stream = TlsStream::connect(tls_service(service), config, LONG).unwrap();
    echo(&mut stream, length, length as u32);
    let agreed = (stream.version().unwrap(), stream.suite().unwrap());
    stream.close(LONG).unwrap();
    (agreed.0, agreed.1, openssl_agreed(service))
}

fn agreed_text(suite: CipherSuite, out: &mut [u8; 64]) -> &str {
    format_into(out, format_args!("TLSv1.2 {}", openssl_name(suite)))
}

hermes::ktest! {
    fn each_suite_of_12_with_a_p256_chain() {
        let _ = interface();
        let mut answer = [0; 128];
        println!("tls12: the peer is {}", ask("tls-openssl", &mut answer));
        for suite in TLS12_SUITES {
            let start = hermes::time::uptime_millis();
            let (version, agreed, openssl) = round_trip("tls12-p256", config(core::slice::from_ref(suite)), 15_000);
            println!("tls12: {:?} in {} ms", suite, hermes::time::uptime_millis() - start);
            assert_eq!((version, agreed), (Version::Tls12, *suite));
            let mut want = [0; 64];
            assert_eq!(openssl, agreed_text(*suite, &mut want));
        }
    }

    fn an_ed25519_server_of_12_alone() {
        // OpenSSL picks, by its own preference, and the two have to agree on what it picked.
        let (version, suite, openssl) = round_trip("tls12", config(TLS12_SUITES), 3000);
        assert_eq!(version, Version::Tls12);
        let mut want = [0; 64];
        assert_eq!(openssl, agreed_text(suite, &mut want));
    }

    fn both_versions_offered_get_13_where_it_is_and_12_where_not() {
        let (version, _, openssl) = round_trip("tls-any", config(BOTH_VERSIONS), 1000);
        assert_eq!(version, Version::Tls13);
        assert!(openssl.starts_with("TLSv1.3 "), "{openssl}");
        let (version, _, openssl) = round_trip("tls12", config(BOTH_VERSIONS), 1000);
        assert_eq!(version, Version::Tls12);
        assert!(openssl.starts_with("TLSv1.2 "), "{openssl}");
        // A server of both, which marks its random when it gives 1.2: this client asked for 1.2 alone.
        let (version, _, openssl) = round_trip("tls-any", config(TLS12_SUITES), 1000);
        assert_eq!(version, Version::Tls12);
        assert!(openssl.starts_with("TLSv1.2 "), "{openssl}");
    }

    fn psks_and_a_wrong_one() {
        for suite in PSK_SUITES {
            let mut psk = config(core::slice::from_ref(suite));
            psk.psk = Some(PSK);
            let (version, agreed, openssl) = round_trip("tls12-psk", psk, 5000);
            assert_eq!((version, agreed), (Version::Tls12, *suite));
            let mut want = [0; 64];
            assert_eq!(openssl, agreed_text(*suite, &mut want));
        }
        let mut wrong = config(PSK_SUITES);
        wrong.psk = Some(Psk { identity: b"hermes", key: &[0x12; 16] });
        match TlsStream::connect(tls_service("tls12-psk"), wrong, LONG) {
            Err(TlsStreamError::Tls(TlsError::Received(Alert::BadRecordMac))) => {}
            other => panic!("{:?}", other.map(|_| ())),
        }
    }

    // The anchors are what the tags say: a P-256 chain is refused by a tag of the Ed25519 CA alone.
    fn certificates_are_checked_against_the_tags() {
        tls_credentials::add(1, CredentialType::CaCertificate, CA_ED25519).unwrap();
        tls_credentials::add(2, CredentialType::CaCertificate, CA_P256).unwrap();
        assert_eq!(tls_credentials::add(2, CredentialType::CaCertificate, CA_P256), Err(CredentialError::Exists));
        tls_credentials::add(3, CredentialType::Psk, &PSK_KEY).unwrap();
        tls_credentials::add(3, CredentialType::PskId, b"hermes").unwrap();
        assert!(matches!(Credentials::from_tags(&[9]), Err(CredentialError::NotFound)));

        let ed25519_only = Credentials::from_tags(&[1]).unwrap();
        let refused = TlsStream::connect(tls_service("tls12-p256"), ed25519_only.client_config("peer.test", TLS12_SUITES), LONG);
        assert_eq!(refused.err(), Some(TlsStreamError::Tls(TlsError::Certificate(X509Error::UnknownIssuer))));
        let both = Credentials::from_tags(&[1, 2]).unwrap();
        let (version, _, _) = round_trip("tls12-p256", both.client_config("peer.test", TLS12_SUITES), 500);
        assert_eq!(version, Version::Tls12);
        let p256 = Credentials::from_tags(&[2]).unwrap();
        let (version, _, _) = round_trip("tls12-p256", p256.client_config("peer.test", TLS12_SUITES), 500);
        assert_eq!(version, Version::Tls12);
        let psk = Credentials::from_tags(&[3]).unwrap();
        let (_, suite, _) = round_trip("tls12-psk", psk.client_config("peer.test", PSK_SUITES), 500);
        assert_eq!(suite, CipherSuite::PskAes128Ccm8);
        tls_credentials::delete(1, CredentialType::CaCertificate).unwrap();
        assert!(matches!(Credentials::from_tags(&[1]), Err(CredentialError::NotFound)));
    }

    fn openssl_is_happy_with_the_server() {
        TLS_SERVER.start();
        TLS_READY.take(LONG).unwrap();
        let mut answer = [0; 160];
        for (index, mode) in ["ECDHE-ECDSA-AES128-GCM-SHA256", "ECDHE-ECDSA-CHACHA20-POLY1305",
            "ECDHE-ECDSA-AES256-GCM-SHA384", "ECDHE-ECDSA-AES128-CCM8", "psk", "any"].iter().enumerate()
        {
            let mut question = [0; 96];
            let question = format_into(&mut question, format_args!("tls12-connect 8443 20000 {} {mode}", index + 20));
            let line = ask(question, &mut answer);
            println!("tls12: {mode}: {line}");
            let wanted = match *mode {
                "psk" => "ok TLSv1.2_PSK-AES128-CCM8 ",
                "any" => "ok TLSv1.3_TLS_AES_128_GCM_SHA256 ",
                suite => {
                    assert!(line.starts_with("ok TLSv1.2_") && line[11..].starts_with(suite), "{line}");
                    continue;
                }
            };
            assert!(line.starts_with(wanted), "{line}");
        }
        TLS_DONE.take(LONG).unwrap();
    }
}

hermes::thread!(TLS_SERVER, stack = 65536, priority = 15, tls_server);
static TLS_READY: Semaphore = Semaphore::new(0, 1);
static TLS_DONE: Semaphore = Semaphore::new(0, 1);

/// Echoes each connection until OpenSSL closes it, as `tls12-connect` expects, with the P-256 chain, its
/// key and the PSK, all from tags, and suites of both versions.
fn tls_server() {
    static SUITES: &[CipherSuite] = &[
        CipherSuite::Aes128GcmSha256,
        CipherSuite::EcdheEcdsaAes128GcmSha256,
        CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256,
        CipherSuite::EcdheEcdsaAes256GcmSha384,
        CipherSuite::EcdheEcdsaAes128Ccm8,
        CipherSuite::PskAes128Ccm8,
    ];
    tls_credentials::add(10, CredentialType::PublicCertificate, SERVER_P256).unwrap();
    tls_credentials::add(10, CredentialType::PrivateKey, SERVER_P256_KEY).unwrap();
    tls_credentials::add(11, CredentialType::PublicCertificate, INTER_P256).unwrap();
    tls_credentials::add(11, CredentialType::Psk, &PSK_KEY).unwrap();
    tls_credentials::add(11, CredentialType::PskId, b"hermes").unwrap();
    let credentials = Credentials::from_tags(&[10, 11]).unwrap();
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8443), 1).unwrap();
    TLS_READY.give();
    for _ in 0..6 {
        let (tcp, _) = listener.accept(LONG).unwrap();
        let mut stream = TlsStream::accept(tcp, credentials.server_config(SUITES), LONG).unwrap();
        let mut buffer = [0; 4096];
        loop {
            let count = stream.read(&mut buffer, LONG).unwrap();
            if count == 0 {
                break;
            }
            stream.write_all(&buffer[..count], LONG).unwrap();
        }
        stream.close(LONG).unwrap();
    }
    TLS_DONE.give();
}

hermes::ktest_main!("net_tls12");
