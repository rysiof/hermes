//! DTLS 1.2 against OpenSSL's own `s_server -dtls1_2` and `s_client -dtls1_2`, through QEMU's slirp and a
//! relay of `tools/net_peer/dtls_peer.py`'s that loses the datagrams a case names, so that retransmission
//! is shown here and not only on the host. What OpenSSL says it agreed on is asked of it after each. See
//! DESIGN.md §7.69.
#![no_std]
#![no_main]

use hermes::crypto::p256::SigningKey;
use hermes::net::dtls::{DtlsConfig, DtlsSocket};
use hermes::net::socket::UdpSocket;
use hermes::net::tls::{CipherSuite, ClientConfig, PSK_SUITES, Psk, ServerConfig, ServerKey, TLS12_SUITES};
use hermes::println;
use hermes::sync::Semaphore;

include!("common.rs");

use hermes_test_certs::{ANCHORS, INTER_P256, SERVER_P256, SERVER_P256_SCALAR};

const PSK_KEY: [u8; 16] = [0x11; 16];
static PSK: Psk<'static> = Psk {
    identity: b"hermes",
    key: &PSK_KEY,
};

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

fn config(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", ANCHORS);
    config.cipher_suites = suites;
    config.psk = Some(PSK);
    config
}

/// s_server with `mode`, losing `lose`, behind a relay: its address.
fn s_server(mode: &str, lose: &str) -> SocketAddr {
    let mut question = [0; 96];
    let mut answer = [0; 64];
    let port = ask(
        format_into(&mut question, format_args!("dtls-server {mode} {lose}")),
        &mut answer,
    );
    SocketAddr::new(HOST, port.parse().unwrap())
}

/// What s_server agreed on, and what its relay did.
fn s_server_said() -> &'static str {
    static mut ANSWER: [u8; 160] = [0; 160];
    // SAFETY: cases run one at a time, and this is the only user.
    let answer = unsafe { &mut *(&raw mut ANSWER) };
    ask("dtls-server-said", answer)
}

/// A line to s_server, which types it back, and back here.
fn echo(socket: &mut DtlsSocket<'_>, index: u32) {
    let mut line = [0; 48];
    let line = format_into(&mut line, format_args!("hermes {index}\n"));
    socket.send(line.as_bytes(), LONG).unwrap();
    let mut back = [0; 64];
    let count = socket.recv(&mut back, LONG).unwrap();
    assert_eq!(&back[..count], line.as_bytes());
}

hermes::ktest! {
    fn a_client_of_each_suite_against_s_server() {
        let _ = interface();
        for (index, suite) in TLS12_SUITES.iter().chain(PSK_SUITES).enumerate() {
            let mode = if suite.key_exchange() == Some(hermes::net::tls::KeyExchange::Psk) { "psk" } else { openssl_name(*suite) };
            if mode == "psk" && *suite != CipherSuite::PskAes128Ccm8 {
                // s_server's PSK mode is CCM-8 alone.
                continue;
            }
            let server = s_server(mode, "-");
            let start = hermes::time::uptime_millis();
            let mut socket = DtlsSocket::connect(server, config(core::slice::from_ref(suite)), DtlsConfig::DEFAULT, LONG).unwrap();
            println!("dtls: {:?}: a handshake with s_server in {} ms", suite, hermes::time::uptime_millis() - start);
            assert_eq!(socket.suite(), Some(*suite));
            echo(&mut socket, index as u32);
            socket.close().unwrap();
            let said = s_server_said();
            assert!(said.starts_with(openssl_name(*suite)), "{said}");
            assert!(said.contains("lost=-"), "{said}");
        }
    }

    fn datagrams_lost_are_sent_again() {
        // s_server's first HelloVerifyRequest, then its first datagram after the cookie, and this end's
        // hello sent again for it: three lost, three waits, each twice the last.
        let server = s_server("ECDHE-ECDSA-AES128-GCM-SHA256", "o0,o2,i3");
        let dtls = DtlsConfig { handshake_timeout_min_ms: 500, max_datagram: 300, ..DtlsConfig::DEFAULT };
        let start = hermes::time::uptime_millis();
        let mut socket = DtlsSocket::connect(server, config(TLS12_SUITES), dtls, LONG).unwrap();
        let took = hermes::time::uptime_millis() - start;
        println!("dtls: three datagrams lost, and the handshake took {took} ms");
        echo(&mut socket, 99);
        socket.close().unwrap();
        let said = s_server_said();
        println!("dtls: s_server's relay: {said}");
        assert!(said.contains("lost=o0,o2,i3"), "{said}");
        assert!(took >= 1500, "three timeouts of at least 500 ms, and it took {took}");
    }

    fn s_client_against_the_server() {
        DTLS_SERVER.start();
        DTLS_READY.take(LONG).unwrap();
        let mut answer = [0; 160];
        for (mode, lose) in [
            ("ECDHE-ECDSA-AES128-GCM-SHA256", "-"),
            ("ECDHE-ECDSA-CHACHA20-POLY1305", "-"),
            ("ECDHE-ECDSA-AES256-GCM-SHA384", "-"),
            ("ECDHE-ECDSA-AES128-CCM8", "-"),
            ("psk", "-"),
            // s_client's first hello after the cookie, and this server's first datagram of its flight.
            ("ECDHE-ECDSA-AES128-GCM-SHA256", "o1,i1"),
        ] {
            let mut question = [0; 96];
            let question = format_into(&mut question, format_args!("dtls-client 4433 {mode} {lose}"));
            let line = ask(question, &mut answer);
            println!("dtls: s_client {mode} {lose}: {line}");
            assert!(line.starts_with("ok "), "{line}");
            let wanted = if mode == "psk" { "PSK-AES128-CCM8" } else { mode };
            assert!(line[3..].starts_with(wanted), "{line}");
            if lose != "-" {
                assert!(line.contains("lost=o1,i1"), "{line}");
            }
        }
        DTLS_DONE.take(LONG).unwrap();
    }
}

hermes::thread!(DTLS_SERVER, stack = 65536, priority = 15, dtls_server);
static DTLS_READY: Semaphore = Semaphore::new(0, 1);
static DTLS_DONE: Semaphore = Semaphore::new(0, 1);

/// A server of each connection in turn, on port 4433: the cookie, the handshake, one line echoed.
fn dtls_server() {
    static SUITES: &[CipherSuite] = &[
        CipherSuite::EcdheEcdsaAes128GcmSha256,
        CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256,
        CipherSuite::EcdheEcdsaAes256GcmSha384,
        CipherSuite::EcdheEcdsaAes128Ccm8,
        CipherSuite::PskAes128Ccm8,
    ];
    let key = SigningKey::from_secret(SERVER_P256_SCALAR).unwrap();
    let config = ServerConfig {
        certificate_chain: &[SERVER_P256, INTER_P256],
        key: Some(ServerKey::P256(&key)),
        cipher_suites: SUITES,
        psks: core::slice::from_ref(&PSK),
        alpn: &[],
    };
    let dtls = DtlsConfig {
        handshake_timeout_min_ms: 500,
        max_datagram: 300,
        ..DtlsConfig::DEFAULT
    };
    let mut ready = false;
    for _ in 0..6 {
        let udp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4433)).unwrap();
        if !ready {
            DTLS_READY.give();
            ready = true;
        }
        let mut socket = DtlsSocket::accept(udp, config, dtls, LONG).unwrap();
        let mut line = [0; 128];
        let count = socket.recv(&mut line, LONG).unwrap();
        socket.send(&line[..count], LONG).unwrap();
        // s_client is killed once it has its line, with no close_notify: whatever else comes is waited for
        // a moment and no more.
        let _ = socket.recv(&mut line, Timeout::from_millis(500));
    }
    DTLS_DONE.give();
}

hermes::ktest_main!("net_dtls");
