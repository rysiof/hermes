//! TLS 1.3 against OpenSSL, through QEMU's slirp: Python's ssl module in `tools/net_peer` as the server for
//! the image's client, with certificates it trusts and others it mustn't, HTTPS and MQTT over that, and then
//! as the client of the image's own server. What OpenSSL says it agreed on is asked of it afterwards, so
//! each end's view is checked by the other's.
#![no_std]
#![no_main]

use hermes::crc::crc32_ieee_update;
use hermes::crypto::ed25519::SigningKey;
use hermes::net::http;
use hermes::net::mqtt::{self, Qos};
use hermes::net::socket::TcpListener;
use hermes::net::tls::{
    Alert, CipherSuite, ClientConfig, ServerConfig, TlsError, TlsStream, TlsStreamError, X509Error,
};
use hermes::println;
use hermes::sync::Semaphore;

include!("common.rs");

use hermes_test_certs::{ANCHORS, SERVER_ED25519, SERVER_ED25519_SEED};

static SERVER_CHAIN: &[&[u8]] = &[SERVER_ED25519];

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

fn now() -> i64 {
    let mut answer = [0; 32];
    ask("time", &mut answer).parse().unwrap()
}

fn config(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", ANCHORS);
    config.cipher_suites = suites;
    config
}

/// Sends a stream both ends can work out, has it echoed, and checks it all came back.
fn echo(stream: &mut TlsStream<'_>, length: usize, seed: u32) {
    static mut OUT: [u8; 32768] = [0; 32768];
    static mut BACK: [u8; 32768] = [0; 32768];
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

fn refused(service: &str, config: ClientConfig<'static>) -> TlsStreamError {
    match TlsStream::connect(tls_service(service), config, LONG) {
        Ok(_) => panic!("{service} was trusted"),
        Err(error) => error,
    }
}

hermes::ktest! {
    fn an_ed25519_server_is_trusted_with_each_suite() {
        let _ = interface();
        let mut answer = [0; 128];
        println!("tls: the peer is {}", ask("tls-openssl", &mut answer));
        let start = hermes::time::uptime_millis();
        let mut stream = TlsStream::connect(tls_service("tls"), config(&[CipherSuite::Aes128GcmSha256]), LONG).unwrap();
        println!("tls: a handshake with OpenSSL took {} ms", hermes::time::uptime_millis() - start);
        assert_eq!(stream.suite(), Some(CipherSuite::Aes128GcmSha256));
        echo(&mut stream, 20_000, 1);
        stream.close(LONG).unwrap();
        assert_eq!(openssl_agreed("tls"), "TLSv1.3 TLS_AES_128_GCM_SHA256");

        let mut stream =
            TlsStream::connect(tls_service("tls"), config(&[CipherSuite::ChaCha20Poly1305Sha256]), LONG).unwrap();
        echo(&mut stream, 20_000, 2);
        stream.close(LONG).unwrap();
        assert_eq!(openssl_agreed("tls"), "TLSv1.3 TLS_CHACHA20_POLY1305_SHA256");
    }

    fn a_p256_chain_with_an_intermediate_is_trusted() {
        let mut stream = TlsStream::connect(tls_service("tls-p256"), config(&[CipherSuite::Aes128GcmSha256]), LONG).unwrap();
        echo(&mut stream, 1000, 3);
        stream.close(LONG).unwrap();
        assert_eq!(openssl_agreed("tls-p256"), "TLSv1.3 TLS_AES_128_GCM_SHA256");
    }

    fn a_certificate_is_checked_against_the_time_when_it_is_known() {
        let at = config(hermes_crypto::tls::DEFAULT_SUITES).at(now());
        assert_eq!(refused("tls-expired", at), TlsStreamError::Tls(TlsError::Certificate(X509Error::Expired)));
        let mut stream = TlsStream::connect(tls_service("tls"), at, LONG).unwrap();
        echo(&mut stream, 100, 4);
        stream.close(LONG).unwrap();
        // With no time to check against, it's taken, as it's otherwise as good as any.
        let stream = TlsStream::connect(tls_service("tls-expired"), config(hermes_crypto::tls::DEFAULT_SUITES), LONG);
        stream.unwrap().close(LONG).unwrap();
    }

    fn what_isnt_trusted_is_refused() {
        let suites = hermes_crypto::tls::DEFAULT_SUITES;
        assert_eq!(
            refused("tls-other", config(suites)),
            TlsStreamError::Tls(TlsError::Certificate(X509Error::UnknownIssuer))
        );
        // OpenSSL gives up first: with no RSA signature scheme offered, it has nothing to sign with. The
        // certificate itself would be refused too, which the host's tests of x509 show.
        assert_eq!(
            refused("tls-rsa", config(suites)),
            TlsStreamError::Tls(TlsError::Received(Alert::HandshakeFailure))
        );
        let mut wrong_name = config(suites);
        wrong_name.server_name = "other.test";
        assert_eq!(
            refused("tls", wrong_name),
            TlsStreamError::Tls(TlsError::Certificate(X509Error::WrongName))
        );
    }

    fn a_server_of_tls_1_2_only_is_refused() {
        match refused("tls12", config(hermes_crypto::tls::DEFAULT_SUITES)) {
            // OpenSSL finds no 1.2 suite among the client's, before it gets as far as versions.
            TlsStreamError::Tls(TlsError::Received(Alert::HandshakeFailure | Alert::ProtocolVersion)) => {}
            other => panic!("{other:?}"),
        }
    }

    fn a_server_asking_for_a_certificate_gets_none_and_carries_on() {
        let mut stream = TlsStream::connect(tls_service("tls-ask"), config(hermes_crypto::tls::DEFAULT_SUITES), LONG).unwrap();
        echo(&mut stream, 5000, 5);
        stream.close(LONG).unwrap();
    }

    fn keys_move_on_and_openssl_follows() {
        let mut stream = TlsStream::connect(tls_service("tls"), config(hermes_crypto::tls::DEFAULT_SUITES), LONG).unwrap();
        echo(&mut stream, 100, 6);
        for _ in 0..3 {
            // Asking for OpenSSL's to move on too, so its KeyUpdate comes back.
            stream.update_keys(true, LONG).unwrap();
            echo(&mut stream, 3000, 7);
        }
        stream.close(LONG).unwrap();
    }

    fn https_comes_back() {
        static mut BODY: [u8; 110_000] = [0; 110_000];
        // SAFETY: as in `openssl_agreed`.
        let body = unsafe { &mut *(&raw mut BODY) };
        let https = tls_service("https");
        let tls = config(hermes_crypto::tls::DEFAULT_SUITES);
        let response = http::request_tls(https, tls, "GET", "/hello", &[], body, LONG).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(&body[..response.length], b"hello from python\n");
        // What the same server says in the clear, to the same request.
        let plain = http::request(service("http"), "GET", "peer.test", "/hello", &[], body, LONG).unwrap();
        assert_eq!((plain.status, &body[..plain.length]), (200, &b"hello from python\n"[..]));
        let response = http::request_tls(https, tls, "GET", "/chunked", &[], body, LONG).unwrap();
        assert_eq!(&body[..response.length], b"first second third");
        let response = http::request_tls(https, tls, "GET", "/long", &[], body, LONG).unwrap();
        assert_eq!(response.length, 100_000);
        let mut expected = [0; 1000];
        let mut stream = Stream::new(77);
        for piece in body[..100_000].chunks(1000) {
            stream.fill(&mut expected);
            assert!(piece == expected);
        }
        let data = [0x42; 3000];
        let response = http::request_tls(https, tls, "POST", "/anything", &data, body, LONG).unwrap();
        let mut expected = [0; 64];
        let expected = format_into(&mut expected, format_args!("got 3000 crc={:08x}", crc32_ieee_update(0, &data)));
        assert_eq!(&body[..response.length], expected.as_bytes());
    }

    fn mqtt_over_tls() {
        let broker = tls_service("mqtts");
        let tls = config(hermes_crypto::tls::DEFAULT_SUITES);
        let mut client = mqtt::Client::<512, TlsStream>::connect_tls(broker, tls, b"hermes-tls", 30, LONG).unwrap();
        client.subscribe(b"tls/topic", Qos::AtLeastOnce, LONG).unwrap();
        client.publish(b"tls/topic", b"sealed", Qos::AtLeastOnce, LONG).unwrap();
        let message = client.receive(LONG).unwrap().unwrap();
        assert_eq!((message.topic, message.payload), (&b"tls/topic"[..], &b"sealed"[..]));
        client.disconnect(LONG).unwrap();
    }

    fn openssl_is_happy_with_the_server() {
        TLS_SERVER.start();
        TLS_READY.take(LONG).unwrap();
        let mut answer = [0; 128];
        let line = ask("tls-connect 8443 30000 9", &mut answer);
        assert!(line.starts_with("ok TLSv1.3_TLS_"), "{line}");
        TLS_DONE.take(LONG).unwrap();
    }
}

hermes::thread!(TLS_SERVER, stack = 65536, priority = 15, tls_server);
static TLS_READY: Semaphore = Semaphore::new(0, 1);
static TLS_DONE: Semaphore = Semaphore::new(0, 1);

/// One connection, echoed until OpenSSL closes it, as `tls-connect` expects.
fn tls_server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8443), 1).unwrap();
    TLS_READY.give();
    let (tcp, _) = listener.accept(LONG).unwrap();
    let key = SigningKey::from_seed(SERVER_ED25519_SEED);
    let config = ServerConfig {
        certificate_chain: SERVER_CHAIN,
        key: Some(hermes_crypto::tls::ServerKey::Ed25519(&key)),
        psks: &[],
        alpn: &[],
        cipher_suites: hermes_crypto::tls::DEFAULT_SUITES,
    };
    let mut stream = TlsStream::accept(tcp, config, LONG).unwrap();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer, LONG).unwrap();
        if count == 0 {
            break;
        }
        stream.write_all(&buffer[..count], LONG).unwrap();
    }
    stream.close(LONG).unwrap();
    TLS_DONE.give();
}

hermes::ktest_main!("net_tls");
