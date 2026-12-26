//! TLS 1.2's two ends against each other, in memory, and against hellos written by hand to say what no
//! real peer would. Agreeing with itself proves little: `tests/net:tls12` and the OpenSSL test here hold
//! each end to OpenSSL's.

extern crate std;

use super::super::*;
use super::DOWNGRADE_SENTINEL;
use std::vec;
use std::vec::Vec;

macro_rules! cert {
    ($name:literal) => {
        include_bytes!(concat!("../../../../../tools/net_peer/certs/", $name)).as_slice()
    };
}

const CA_ED25519: &[u8] = cert!("ca-ed25519.der");
const CA_P256: &[u8] = cert!("ca-p256.der");
const CA_OTHER: &[u8] = cert!("ca-other.der");
const SERVER_ED25519: &[u8] = cert!("server-ed25519.der");
const SERVER_SEED: &[u8] = cert!("server-ed25519.seed");
const SERVER_P256: &[u8] = cert!("server-p256.der");
const INTER_P256: &[u8] = cert!("inter-p256.der");
const SERVER_P256_SCALAR: &[u8] = cert!("server-p256.scalar");
const ANCHORS: &[&[u8]] = &[CA_ED25519, CA_P256];
const NOW: i64 = 1_793_664_000;

const PSKS: &[Psk<'static>] = &[
    Psk {
        identity: b"hermes",
        key: &[0x11; 16],
    },
    Psk {
        identity: b"other",
        key: &[0x22; 32],
    },
];

type Tls<'a> = Connection<'a, Vec<u8>>;

fn buffers() -> Buffers<Vec<u8>> {
    Buffers {
        rx: vec![0; MAX_RECORD],
        tx: vec![0; 3 * MAX_RECORD],
        hs: vec![0; 4096],
    }
}

fn random(seed: u8) -> [u8; 64] {
    core::array::from_fn(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
}

fn ed_key() -> ed25519::SigningKey {
    ed25519::SigningKey::from_seed(SERVER_SEED.try_into().unwrap())
}

fn p256_key() -> crate::p256::SigningKey {
    crate::p256::SigningKey::from_secret(SERVER_P256_SCALAR.try_into().unwrap()).unwrap()
}

fn client(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", ANCHORS).at(NOW);
    config.cipher_suites = suites;
    config
}

fn psk_client(suites: &'static [CipherSuite], psk: Psk<'static>) -> ClientConfig<'static> {
    let mut config = client(suites);
    config.psk = Some(psk);
    config
}

fn server<'a>(key: ServerKey<'a>, suites: &'a [CipherSuite]) -> ServerConfig<'a> {
    let chain: &'static [&'static [u8]] = match key {
        ServerKey::Ed25519(_) => &[SERVER_ED25519],
        ServerKey::P256(_) => &[SERVER_P256, INTER_P256],
    };
    ServerConfig {
        certificate_chain: chain,
        key: Some(key),
        cipher_suites: suites,
        psks: PSKS,
        alpn: &[],
    }
}

#[test]
fn alpn_in_12s_hellos() {
    let key = ed_key();
    let mut config = client(TLS12_SUITES);
    config.alpn = &[b"http/1.1", b"h2"];
    let mut c = Tls::client(config, random(1), buffers()).unwrap();
    let mut served = server(ServerKey::Ed25519(&key), TLS12_SUITES);
    served.alpn = &[b"h2"];
    let mut s = Tls::server(served, random(2), buffers());
    handshake(&mut c, &mut s);
    connected(&c, &s);
    assert_eq!((c.alpn(), s.alpn()), (Some(&b"h2"[..]), Some(&b"h2"[..])));

    let mut config = client(TLS12_SUITES);
    config.alpn = &[b"http/1.1"];
    let mut c = Tls::client(config, random(1), buffers()).unwrap();
    let mut served = server(ServerKey::Ed25519(&key), TLS12_SUITES);
    served.alpn = &[b"h2"];
    let mut s = Tls::server(served, random(2), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::NoApplicationProtocol)));
}

fn psk_server(suites: &'static [CipherSuite]) -> ServerConfig<'static> {
    ServerConfig {
        certificate_chain: &[],
        key: None,
        cipher_suites: suites,
        psks: PSKS,
        alpn: &[],
    }
}

/// Moves what each has to send to the other, with `meddle` seeing each lot the client sends first, until
/// neither has anything more to say.
fn exchange(client: &mut Tls<'_>, server: &mut Tls<'_>, meddle: &mut dyn FnMut(&mut Vec<u8>)) {
    for _ in 0..1000 {
        let moved = pass(client, server, meddle) | pass(server, client, &mut |_| {});
        if !moved {
            return;
        }
    }
    panic!("they never stopped talking");
}

fn pass(from: &mut Tls<'_>, to: &mut Tls<'_>, meddle: &mut dyn FnMut(&mut Vec<u8>)) -> bool {
    let mut data = from.outgoing().to_vec();
    if data.is_empty() {
        return false;
    }
    let length = data.len();
    meddle(&mut data);
    let taken = to.receive(&data).unwrap_or(data.len());
    from.sent(if to.error().is_some() || taken == data.len() {
        length
    } else {
        taken
    });
    taken > 0 || to.error().is_some()
}

fn handshake(client: &mut Tls<'_>, server: &mut Tls<'_>) {
    exchange(client, server, &mut |_| {});
}

/// Data both ways, a little and then more than a record, and close_notify.
fn talk(client: &mut Tls<'_>, server: &mut Tls<'_>) {
    assert_eq!(client.write(b"hello, server"), Ok(13));
    handshake(client, server);
    let mut out = [0; 64];
    assert_eq!(server.read(&mut out), Ok(13));
    assert_eq!(&out[..13], b"hello, server");
    let data: Vec<u8> = (0..40_000u32).map(|i| (i * 7 + i / 300) as u8).collect();
    let mut written = 0;
    let mut got = Vec::new();
    let mut buffer = [0; 1000];
    for _ in 0..1000 {
        if written < data.len() {
            written += server.write(&data[written..]).unwrap();
        }
        handshake(client, server);
        loop {
            let count = client.read(&mut buffer).unwrap();
            if count == 0 {
                break;
            }
            got.extend_from_slice(&buffer[..count]);
        }
        if got.len() == data.len() {
            break;
        }
    }
    assert!(got == data, "{} of {} came back", got.len(), data.len());
    client.close();
    handshake(client, server);
    assert!(server.is_peer_closed());
    assert_eq!(client.write(b"more"), Err(TlsError::Closed));
}

fn connected(client: &Tls<'_>, server: &Tls<'_>) {
    assert!(
        client.is_connected() && server.is_connected(),
        "client {:?}, server {:?}",
        client.error(),
        server.error()
    );
}

#[test]
fn every_suite_with_certificates_and_either_key() {
    let (ed, p256) = (ed_key(), p256_key());
    for key in [ServerKey::Ed25519(&ed), ServerKey::P256(&p256)] {
        for suite in TLS12_SUITES {
            let mut c = Tls::client(client(core::slice::from_ref(suite)), random(1), buffers()).unwrap();
            let mut s = Tls::server(server(key, TLS12_SUITES), random(2), buffers());
            handshake(&mut c, &mut s);
            connected(&c, &s);
            assert_eq!((c.version(), c.suite()), (Some(Version::Tls12), Some(*suite)));
            assert_eq!((s.version(), s.suite()), (Some(Version::Tls12), Some(*suite)));
            talk(&mut c, &mut s);
        }
    }
}

#[test]
fn psks_connect_and_the_wrong_one_does_not() {
    for suite in PSK_SUITES {
        let mut c = Tls::client(psk_client(core::slice::from_ref(suite), PSKS[1]), random(3), buffers()).unwrap();
        let mut s = Tls::server(psk_server(PSK_SUITES), random(4), buffers());
        handshake(&mut c, &mut s);
        connected(&c, &s);
        assert_eq!(s.suite(), Some(*suite));
        talk(&mut c, &mut s);
    }
    // An identity the server doesn't know.
    let stranger = Psk {
        identity: b"stranger",
        key: &[0x11; 16],
    };
    let mut c = Tls::client(psk_client(PSK_SUITES, stranger), random(3), buffers()).unwrap();
    let mut s = Tls::server(psk_server(PSK_SUITES), random(4), buffers());
    handshake(&mut c, &mut s);
    // It fails as a wrong key does, at the client's Finished, so the server never says which it was.
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::BadRecordMac)));
    assert_eq!(c.error(), Some(TlsError::Received(Alert::BadRecordMac)));
    // A known identity with the wrong key: the client's Finished doesn't open.
    let wrong = Psk {
        identity: b"hermes",
        key: &[0x12; 16],
    };
    let mut c = Tls::client(psk_client(PSK_SUITES, wrong), random(3), buffers()).unwrap();
    let mut s = Tls::server(psk_server(PSK_SUITES), random(4), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::BadRecordMac)));
    assert!(!c.is_connected());
    // A PSK suite is never offered without a PSK, so a client with PSK suites alone has nothing to offer,
    // and with certificates' too, a server of PSKs alone has nothing in common with it.
    assert!(matches!(
        Tls::client(client(PSK_SUITES), random(3), buffers()),
        Err(TlsError::Unsupported)
    ));
    let mut c = Tls::client(
        client(&[CipherSuite::PskAes128Ccm8, CipherSuite::EcdheEcdsaAes128Ccm8]),
        random(3),
        buffers(),
    )
    .unwrap();
    let mut s = Tls::server(psk_server(PSK_SUITES), random(4), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::HandshakeFailure)));
}

#[test]
fn the_version_is_the_one_both_do_and_13_first() {
    let ed = ed_key();
    let key = ServerKey::Ed25519(&ed);
    for (client_suites, server_suites, version) in [
        (BOTH_VERSIONS, BOTH_VERSIONS, Version::Tls13),
        (BOTH_VERSIONS, TLS12_SUITES, Version::Tls12),
        (TLS12_SUITES, BOTH_VERSIONS, Version::Tls12),
        (BOTH_VERSIONS, DEFAULT_SUITES, Version::Tls13),
    ] {
        let mut c = Tls::client(client(client_suites), random(5), buffers()).unwrap();
        let mut s = Tls::server(server(key, server_suites), random(6), buffers());
        let mut hello = Vec::new();
        exchange(&mut c, &mut s, &mut |data| {
            if hello.is_empty() {
                hello = data.clone();
            }
        });
        connected(&c, &s);
        assert_eq!(c.version(), Some(version));
        assert_eq!(s.version(), Some(version));
    }
    // A server that does both, giving 1.2 to a client of 1.2 alone, says so in its random.
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(key, BOTH_VERSIONS), random(6), buffers());
    s.receive(c.outgoing()).unwrap();
    // The ServerHello's random is after its record header, its handshake header and its version.
    assert_eq!(s.outgoing()[35..43], DOWNGRADE_SENTINEL);
    let mut s = Tls::server(server(key, TLS12_SUITES), random(6), buffers());
    s.receive(c.outgoing()).unwrap();
    assert_ne!(s.outgoing()[35..43], DOWNGRADE_SENTINEL);
    c.sent(usize::MAX);

    // No version in common, either way round.
    let mut c = Tls::client(client(DEFAULT_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(key, TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::ProtocolVersion)));
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(key, DEFAULT_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::ProtocolVersion)));
}

/// Replaces the one place `from` is in `data` with `to`, which is as long.
fn replace(data: &mut [u8], from: &[u8], to: &[u8]) -> bool {
    assert_eq!(from.len(), to.len());
    match data.windows(from.len()).position(|window| window == from) {
        Some(at) => {
            data[at..at + to.len()].copy_from_slice(to);
            true
        }
        None => false,
    }
}

/// Someone in the middle takes 1.3 out of the client's hello: the server, doing both, gives 1.2 with
/// the sentinel, and the client, having offered 1.3, notices at once.
#[test]
fn a_downgrade_is_noticed() {
    let ed = ed_key();
    let mut c = Tls::client(client(BOTH_VERSIONS), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), BOTH_VERSIONS), random(6), buffers());
    let mut changed = false;
    exchange(&mut c, &mut s, &mut |data| {
        // supported_versions, 1.3 then 1.2, made 1.2 twice.
        changed |= replace(data, &[0, 43, 0, 5, 4, 3, 4, 3, 3], &[0, 43, 0, 5, 4, 3, 3, 3, 3]);
    });
    assert!(changed);
    assert_eq!(s.version(), Some(Version::Tls12));
    assert_eq!(c.error(), Some(TlsError::Sent(Alert::IllegalParameter)));
}

/// A record of `content` holding `body`, in the clear.
fn plain_record(content: u8, body: &[u8]) -> Vec<u8> {
    [&[content, 3, 3][..], &(body.len() as u16).to_be_bytes(), body].concat()
}

fn handshake_message(kind: u8, body: &[u8]) -> Vec<u8> {
    [&[kind][..], &(body.len() as u32).to_be_bytes()[1..], body].concat()
}

fn ext(kind: u16, body: &[u8]) -> Vec<u8> {
    [&kind.to_be_bytes()[..], &(body.len() as u16).to_be_bytes(), body].concat()
}

/// A TLS 1.2 ClientHello offering `suites`, with `extensions`.
fn client_hello(suites: &[u16], extensions: &[Vec<u8>]) -> Vec<u8> {
    let suites: Vec<u8> = suites.iter().flat_map(|suite| suite.to_be_bytes()).collect();
    let extensions = extensions.concat();
    let body = [
        &[3, 3][..],
        &[0x42; 32],
        &[0],
        &(suites.len() as u16).to_be_bytes(),
        &suites,
        &[1, 0],
        &(extensions.len() as u16).to_be_bytes(),
        &extensions,
    ]
    .concat();
    plain_record(22, &handshake_message(1, &body))
}

/// A TLS 1.2 ServerHello for `suite`, with `extensions`.
fn server_hello(suite: u16, extensions: &[Vec<u8>]) -> Vec<u8> {
    let extensions = extensions.concat();
    let body = [
        &[3, 3][..],
        &[0x24; 32],
        &[0],
        &suite.to_be_bytes(),
        &[0],
        &(extensions.len() as u16).to_be_bytes(),
        &extensions,
    ]
    .concat();
    plain_record(22, &handshake_message(2, &body))
}

fn ems() -> Vec<u8> {
    ext(23, &[])
}

fn empty_renegotiation() -> Vec<u8> {
    ext(0xff01, &[0])
}

fn ecdhe_extensions() -> Vec<Vec<u8>> {
    vec![
        ext(10, &[0, 4, 0, 0x1d, 0, 0x17]),
        ext(13, &[0, 2, 8, 7]),
        ext(11, &[1, 0]),
    ]
}

/// What a server makes of a hello: its answer, or why not.
fn server_answers(hello: &[u8]) -> Result<(), TlsError> {
    let ed = ed_key();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    let _ = s.receive(hello);
    match s.error() {
        Some(error) => Err(error),
        None => {
            assert!(!s.outgoing().is_empty());
            Ok(())
        }
    }
}

/// RFC 7627 and RFC 5746, as a server: no extended master secret, or renegotiation_info that isn't
/// empty, and it's refused.
#[test]
fn a_server_wants_the_extended_master_secret_and_no_renegotiation() {
    let suites = [0xc02b];
    let mut good = ecdhe_extensions();
    good.extend([ems(), empty_renegotiation()]);
    assert_eq!(server_answers(&client_hello(&suites, &good)), Ok(()));
    // The signalling suite in place of the extension is the same.
    let mut scsv = ecdhe_extensions();
    scsv.push(ems());
    assert_eq!(server_answers(&client_hello(&[0xc02b, 0x00ff], &scsv)), Ok(()));

    let mut no_ems = ecdhe_extensions();
    no_ems.push(empty_renegotiation());
    assert_eq!(
        server_answers(&client_hello(&suites, &no_ems)),
        Err(TlsError::Sent(Alert::HandshakeFailure))
    );
    let mut renegotiating = ecdhe_extensions();
    renegotiating.extend([ems(), ext(0xff01, &[12, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])]);
    assert_eq!(
        server_answers(&client_hello(&suites, &renegotiating)),
        Err(TlsError::Sent(Alert::HandshakeFailure))
    );
    // Nothing it can sign that the client takes.
    let mut no_ed25519 = vec![ext(10, &[0, 2, 0, 0x1d]), ext(13, &[0, 2, 4, 3]), ems()];
    no_ed25519.push(empty_renegotiation());
    assert_eq!(
        server_answers(&client_hello(&suites, &no_ed25519)),
        Err(TlsError::Sent(Alert::HandshakeFailure))
    );
}

/// What a client makes of a ServerHello.
fn client_takes(hello: &[u8]) -> Option<TlsError> {
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let _ = c.receive(hello);
    c.error()
}

/// The same as a client.
#[test]
fn a_client_wants_the_extended_master_secret_and_no_renegotiation() {
    let good = vec![ems(), empty_renegotiation(), ext(11, &[1, 0])];
    assert_eq!(client_takes(&server_hello(0xc02b, &good)), None);
    // A server that doesn't send renegotiation_info at all is taken: RFC 5746 leaves that to the client.
    assert_eq!(client_takes(&server_hello(0xc02b, &[ems()])), None);
    assert_eq!(
        client_takes(&server_hello(0xc02b, &[empty_renegotiation()])),
        Some(TlsError::Sent(Alert::HandshakeFailure))
    );
    assert_eq!(
        client_takes(&server_hello(0xc02b, &[ems(), ext(0xff01, &[2, 1, 2])])),
        Some(TlsError::Sent(Alert::HandshakeFailure))
    );
    // A suite it didn't offer, an extension it didn't ask for, compression.
    assert_eq!(
        client_takes(&server_hello(0x00a8, &[ems()])),
        Some(TlsError::Sent(Alert::IllegalParameter))
    );
    assert_eq!(
        client_takes(&server_hello(0xc02b, &[ems(), ext(16, &[0, 3, 2, b'h', b'2'])])),
        Some(TlsError::Sent(Alert::UnsupportedExtension))
    );
}

/// A record sealed with `keys` as the next one from that end.
fn sealed_record(keys: &mut v12::Keys, content: u8, body: &[u8]) -> Vec<u8> {
    let mut buffer = vec![0; 100 + body.len()];
    let mut length = 0;
    let mut out = Out {
        buffer: &mut buffer,
        length: &mut length,
    };
    out.record12(Some(keys), content, None, |w| w.bytes(body)).unwrap();
    buffer.truncate(length);
    buffer
}

/// A HelloRequest from the server, or a ClientHello again from the client, is told no, and nothing changes.
#[test]
fn renegotiation_is_refused_and_the_connection_carries_on() {
    let ed = ed_key();
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    connected(&c, &s);

    let request = sealed_record(s.core.write.tls12().unwrap(), 22, &[0, 0, 0, 0]);
    c.receive(&request).unwrap();
    // A warning, no_renegotiation, sealed.
    let warning = c.outgoing().to_vec();
    assert_eq!(warning[0], 21);
    s.receive(&warning).unwrap();
    c.sent(usize::MAX);
    assert!(c.is_connected() && s.is_connected());

    let mut hello = ecdhe_extensions();
    hello.extend([ems(), empty_renegotiation()]);
    let hello = client_hello(&[0xc02b], &hello);
    let again = sealed_record(c.core.write.tls12().unwrap(), 22, &hello[5..]);
    s.receive(&again).unwrap();
    assert_eq!(s.outgoing()[0], 21);
    handshake(&mut c, &mut s);
    connected(&c, &s);
    talk(&mut c, &mut s);
}

/// With no room to refuse it in, a renegotiation goes unanswered. close_notify always has room.
#[test]
fn renegotiation_asked_for_with_a_full_buffer_is_passed_over_and_a_close_is_still_said() {
    let ed = ed_key();
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    let mut sent = 0;
    while let count @ 1.. = c.write(&[0x5a; 1000]).unwrap() {
        sent += count;
    }
    let length = c.outgoing().len();
    for _ in 0..3 {
        let request = sealed_record(s.core.write.tls12().unwrap(), 22, &[0, 0, 0, 0]);
        c.receive(&request).unwrap();
    }
    assert_eq!(c.outgoing().len(), length);
    c.close();
    let mut out = [0; 1000];
    let mut got = 0;
    while pass(&mut c, &mut s, &mut |_| {}) {
        while let count @ 1.. = s.read(&mut out).unwrap() {
            got += count;
        }
    }
    assert_eq!(got, sent);
    assert!(s.is_peer_closed());
}

#[test]
fn a_finished_that_is_wrong_is_refused_by_either_end() {
    let ed = ed_key();
    for wrong_client in [false, true] {
        let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
        let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
        if wrong_client {
            c.core.wrong_finished = true;
        } else {
            s.core.wrong_finished = true;
        }
        handshake(&mut c, &mut s);
        let (refuser, other) = if wrong_client { (&s, &c) } else { (&c, &s) };
        assert_eq!(refuser.error(), Some(TlsError::Sent(Alert::DecryptError)));
        assert!(!refuser.is_connected());
        assert_eq!(other.error(), Some(TlsError::Received(Alert::DecryptError)));
    }
}

#[test]
fn an_impostor_an_untrusted_ca_and_the_wrong_name_are_refused() {
    let impostor = ed25519::SigningKey::from_seed(&[9; 32]);
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(
        server(ServerKey::Ed25519(&impostor), TLS12_SUITES),
        random(6),
        buffers(),
    );
    handshake(&mut c, &mut s);
    assert_eq!(c.error(), Some(TlsError::Sent(Alert::DecryptError)));

    let ed = ed_key();
    let mut untrusting = client(TLS12_SUITES);
    untrusting.trust.anchors = &[CA_OTHER];
    let mut c = Tls::client(untrusting, random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(c.error(), Some(TlsError::Certificate(X509Error::UnknownIssuer)));
    assert_eq!(s.error(), Some(TlsError::Received(Alert::UnknownCa)));

    let mut misnamed = client(TLS12_SUITES);
    misnamed.server_name = "other.test";
    let mut c = Tls::client(misnamed, random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(c.error(), Some(TlsError::Certificate(X509Error::WrongName)));

    // TLS_PEER_VERIFY_NONE takes the untrusted chain, as it says, and still wants the key to sign.
    untrusting.peer_verify = PeerVerify::None;
    let mut c = Tls::client(untrusting, random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    connected(&c, &s);
    let mut c = Tls::client(untrusting, random(5), buffers()).unwrap();
    let mut s = Tls::server(
        server(ServerKey::Ed25519(&impostor), TLS12_SUITES),
        random(6),
        buffers(),
    );
    handshake(&mut c, &mut s);
    assert_eq!(c.error(), Some(TlsError::Sent(Alert::DecryptError)));
}

/// Any one bit of anything the server sends, changed, and the client mustn't connect. Only the
/// first record's version is ignored, as it is for TLS 1.3, which the client may be expecting.
#[test]
fn every_bit_the_server_sends_matters() {
    let (ed, p256) = (ed_key(), p256_key());
    for (key, suites) in [
        (ServerKey::Ed25519(&ed), &[CipherSuite::EcdheEcdsaAes128GcmSha256][..]),
        (
            ServerKey::P256(&p256),
            &[CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256][..],
        ),
    ] {
        let mut length = 0;
        {
            let c = Tls::client(client(TLS12_SUITES), random(1), buffers()).unwrap();
            let mut s = Tls::server(server(key, suites), random(2), buffers());
            s.receive(c.outgoing()).unwrap();
            length = length.max(s.outgoing().len());
        }
        assert!(length > 400, "the server sent {length}");
        for at in (0..length).filter(|at| !matches!(at, 1 | 2)) {
            let bit = if at % 2 == 0 { 0x01 } else { 0x80 };
            let mut c = Tls::client(client(TLS12_SUITES), random(1), buffers()).unwrap();
            let mut s = Tls::server(server(key, suites), random(2), buffers());
            s.receive(c.outgoing()).unwrap();
            c.sent(usize::MAX);
            let mut flight = s.outgoing().to_vec();
            s.sent(usize::MAX);
            flight[at] ^= bit;
            let _ = c.receive(&flight);
            let _ = s.receive(c.outgoing());
            c.sent(usize::MAX);
            let answer = s.outgoing().to_vec();
            let _ = c.receive(&answer);
            assert!(!c.is_connected(), "byte {at} ^ {bit:#x} went unnoticed");
        }
    }
}

/// A record changed, replayed, or of application data before the Finished: each refused.
#[test]
fn records_are_checked_and_nothing_comes_before_finished() {
    let ed = ed_key();
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    c.write(b"once").unwrap();
    let record = c.outgoing().to_vec();
    c.sent(usize::MAX);
    s.receive(&record).unwrap();
    let mut out = [0; 8];
    assert_eq!(s.read(&mut out), Ok(4));
    // The same record again: its sequence number has gone by, so it doesn't open.
    let _ = s.receive(&record);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::BadRecordMac)));

    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    c.write(b"once").unwrap();
    let mut record = c.outgoing().to_vec();
    *record.last_mut().unwrap() ^= 1;
    let _ = s.receive(&record);
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::BadRecordMac)));

    // The client's flight, with application data sealed where its Finished should be.
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    s.receive(c.outgoing()).unwrap();
    c.sent(usize::MAX);
    c.receive(s.outgoing()).unwrap();
    s.sent(usize::MAX);
    let flight = c.outgoing().to_vec();
    // Key exchange, ChangeCipherSpec, Finished: the last record's the Finished, sealed first in its epoch.
    let mut at = 0;
    let mut records = Vec::new();
    while at < flight.len() {
        let length = usize::from(u16::from_be_bytes([flight[at + 3], flight[at + 4]]));
        records.push(&flight[at..at + 5 + length]);
        at += 5 + length;
    }
    assert_eq!(records.len(), 3);
    let Keys::Tls12(mut keys) = core::mem::replace(&mut c.core.write, Keys::None) else {
        panic!("no keys");
    };
    keys.sequence = 0;
    let early = sealed_record(&mut keys, 23, b"too early");
    s.receive(&[records[0], records[1], &early].concat())
        .unwrap_or_default();
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::UnexpectedMessage)));
    assert_eq!(s.readable(), 0);
    // And in the clear before the ChangeCipherSpec.
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    s.receive(c.outgoing()).unwrap();
    c.sent(usize::MAX);
    let _ = s.receive(&plain_record(23, b"too early"));
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::UnexpectedMessage)));
}

#[test]
fn key_updates_are_not_in_tls12() {
    let ed = ed_key();
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    handshake(&mut c, &mut s);
    assert_eq!(c.update_keys(false), Err(TlsError::Unsupported));
}

/// Garbage, and garbage made of real handshakes of 1.2, at both ends: nothing may panic.
#[test]
fn garbage_never_panics() {
    let ed = ed_key();
    let mut state = 0x9876_5432u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let (hello, flight, answer) = {
        let mut c = Tls::client(psk_client(BOTH_VERSIONS, PSKS[0]), random(1), buffers()).unwrap();
        let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(2), buffers());
        let hello = c.outgoing().to_vec();
        s.receive(&hello).unwrap();
        c.sent(usize::MAX);
        let flight = s.outgoing().to_vec();
        c.receive(&flight).unwrap();
        (hello, flight, c.outgoing().to_vec())
    };
    for round in 0..3000 {
        let source = [&hello, &flight, &answer][round % 3];
        let mut data = source.clone();
        for _ in 0..1 + next() % 6 {
            let at = next() as usize % data.len();
            match next() % 3 {
                0 => data[at] = next() as u8,
                1 => data.truncate(at.max(1)),
                _ => data.insert(at, next() as u8),
            }
        }
        let mut c = Tls::client(psk_client(BOTH_VERSIONS, PSKS[0]), random(1), buffers()).unwrap();
        let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(2), buffers());
        let _ = c.receive(&data);
        let _ = s.receive(&data);
        assert!(!c.is_connected() && !s.is_connected());
    }
}

/// A handshake message split across the ChangeCipherSpec: the client's key exchange whole, then half of
/// another message in the clear, then the ChangeCipherSpec. Keys may not change with half a message held.
#[test]
fn no_message_straddles_the_change_cipher_spec() {
    let ed = ed_key();
    let mut c = Tls::client(client(TLS12_SUITES), random(5), buffers()).unwrap();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    s.receive(c.outgoing()).unwrap();
    c.sent(usize::MAX);
    c.receive(s.outgoing()).unwrap();
    s.sent(usize::MAX);
    let flight = c.outgoing().to_vec();
    let mut at = 0;
    let mut records = Vec::new();
    while at < flight.len() {
        let length = usize::from(u16::from_be_bytes([flight[at + 3], flight[at + 4]]));
        records.push(flight[at..at + 5 + length].to_vec());
        at += 5 + length;
    }
    // Key exchange, ChangeCipherSpec, Finished.
    assert_eq!((records[0][0], records[1][0]), (22, 20));
    let half = plain_record(22, &[20, 0, 0, 12, 1, 2]);
    let _ = s.receive(&[records[0].as_slice(), &half, &records[1]].concat());
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::UnexpectedMessage)));
}

/// A client's P-256 share that isn't a point on the curve is refused, not agreed with.
#[test]
fn a_p256_share_off_the_curve_is_refused() {
    let ed = ed_key();
    let mut s = Tls::server(server(ServerKey::Ed25519(&ed), TLS12_SUITES), random(6), buffers());
    let extensions = vec![
        ext(10, &[0, 2, 0, 0x17]),
        ext(13, &[0, 2, 8, 7]),
        ext(11, &[1, 0]),
        ems(),
        empty_renegotiation(),
    ];
    s.receive(&client_hello(&[0xc02b], &extensions)).unwrap();
    assert!(s.error().is_none());
    // The server's key exchange says P-256 (23), after the curve type 3.
    assert!(s.outgoing().windows(3).any(|w| w == [3, 0, 0x17]));
    s.sent(usize::MAX);
    let mut point = [0x42u8; 65];
    point[0] = 4;
    let exchange = handshake_message(16, &[&[65u8][..], &point].concat());
    let _ = s.receive(&plain_record(22, &exchange));
    assert_eq!(s.error(), Some(TlsError::Sent(Alert::IllegalParameter)));
}
