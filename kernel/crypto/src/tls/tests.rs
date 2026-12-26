//! Both ends here against each other, in memory. That proves only that they agree, which is why the
//! kernel's tests run each against OpenSSL too; what this adds is every way of breaking a handshake that
//! a real peer would never try.

extern crate std;

use super::*;
use std::vec;
use std::vec::Vec;

macro_rules! cert {
    ($name:literal) => {
        include_bytes!(concat!("../../../../tools/net_peer/certs/", $name)).as_slice()
    };
}

const CA_ED25519: &[u8] = cert!("ca-ed25519.der");
const CA_OTHER: &[u8] = cert!("ca-other.der");
const SERVER_ED25519: &[u8] = cert!("server-ed25519.der");
const SERVER_SEED: &[u8] = cert!("server-ed25519.seed");
const NOW: i64 = 1_793_664_000;

const BOTH: &[CipherSuite] = &[CipherSuite::Aes128GcmSha256, CipherSuite::ChaCha20Poly1305Sha256];
const SCHEMES: &[SignatureScheme] = &[SignatureScheme::Ed25519, SignatureScheme::EcdsaP256Sha256];

type Tls<'a> = Connection<'a, Vec<u8>>;

fn buffers() -> Buffers<Vec<u8>> {
    Buffers {
        rx: vec![0; MAX_RECORD],
        tx: vec![0; 8192],
        hs: vec![0; 4096],
    }
}

fn key() -> ed25519::SigningKey {
    ed25519::SigningKey::from_seed(SERVER_SEED.try_into().unwrap())
}

fn client_config<'a>(name: &'a str, anchors: &'a [&'a [u8]], suites: &'a [CipherSuite]) -> ClientConfig<'a> {
    ClientConfig {
        server_name: name,
        trust: Trust {
            anchors,
            now: Some(NOW),
        },
        cipher_suites: suites,
        signature_schemes: SCHEMES,
        psk: None,
        peer_verify: PeerVerify::Required,
        alpn: &[],
    }
}

fn server_config<'a>(key: &'a ed25519::SigningKey, suites: &'a [CipherSuite]) -> ServerConfig<'a> {
    ServerConfig {
        certificate_chain: &[SERVER_ED25519],
        key: Some(ServerKey::Ed25519(key)),
        psks: &[],
        alpn: &[],
        cipher_suites: suites,
    }
}

/// Moves what each has to send to the other, at most `piece` bytes at a time, with `meddle` seeing all
/// that the server sends first. Stops when neither has anything more to say.
fn exchange(client: &mut Tls<'_>, server: &mut Tls<'_>, piece: usize, meddle: &mut dyn FnMut(&mut [u8])) {
    for _ in 0..1000 {
        let moved = pass(client, server, piece, &mut |_| {}) | pass(server, client, piece, meddle);
        if !moved {
            return;
        }
    }
    panic!("they never stopped talking");
}

/// One go from `from` to `to`, saying whether anything moved.
fn pass(from: &mut Tls<'_>, to: &mut Tls<'_>, piece: usize, meddle: &mut dyn FnMut(&mut [u8])) -> bool {
    let mut data = from.outgoing().to_vec();
    if data.is_empty() {
        return false;
    }
    meddle(&mut data);
    let count = data.len().min(piece);
    let taken = to.receive(&data[..count]).unwrap_or(count);
    // Once it's failed, nothing more it's sent can matter.
    from.sent(if to.error().is_some() { data.len() } else { taken });
    taken > 0 || to.error().is_some()
}

fn handshake<'a>(client: &mut Tls<'a>, server: &mut Tls<'a>) {
    exchange(client, server, usize::MAX, &mut |_| {});
}

fn random(seed: u8) -> [u8; 64] {
    core::array::from_fn(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
}

#[test]
fn both_suites_connect_and_carry_data_both_ways() {
    let key = key();
    for suite in BOTH {
        let suites = core::slice::from_ref(suite);
        let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], suites), random(1), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
        handshake(&mut client, &mut server);
        assert!(
            client.is_connected() && server.is_connected(),
            "{:?} {:?}",
            client.error(),
            server.error()
        );
        assert_eq!(client.suite(), Some(*suite));
        assert_eq!(server.suite(), Some(*suite));

        assert_eq!(client.write(b"hello, server"), Ok(13));
        handshake(&mut client, &mut server);
        let mut out = [0; 64];
        assert_eq!(server.read(&mut out), Ok(13));
        assert_eq!(&out[..13], b"hello, server");
        assert_eq!(server.write(b"hello, client"), Ok(13));
        handshake(&mut client, &mut server);
        assert_eq!(client.read(&mut out), Ok(13));
        assert_eq!(&out[..13], b"hello, client");
        assert_eq!(client.read(&mut out), Ok(0));

        client.close();
        handshake(&mut client, &mut server);
        assert!(server.is_peer_closed());
        assert_eq!(server.read(&mut out), Ok(0));
        assert_eq!(client.write(b"more"), Err(TlsError::Closed));
    }
}

#[test]
fn the_servers_preference_wins_and_none_in_common_fails() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
    let chacha_first = &[CipherSuite::ChaCha20Poly1305Sha256, CipherSuite::Aes128GcmSha256];
    let mut server = Tls::server(server_config(&key, chacha_first), random(2), buffers());
    handshake(&mut client, &mut server);
    assert_eq!(client.suite(), Some(CipherSuite::ChaCha20Poly1305Sha256));

    let aes = &[CipherSuite::Aes128GcmSha256];
    let chacha = &[CipherSuite::ChaCha20Poly1305Sha256];
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], aes), random(1), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, chacha), random(2), buffers());
    handshake(&mut client, &mut server);
    assert_eq!(server.error(), Some(TlsError::Sent(Alert::HandshakeFailure)));
    assert_eq!(client.error(), Some(TlsError::Received(Alert::HandshakeFailure)));
}

#[test]
fn an_untrusted_or_misnamed_server_is_refused() {
    let key = key();
    for (name, anchors, why, alert) in [
        ("peer.test", &[CA_OTHER][..], X509Error::UnknownIssuer, Alert::UnknownCa),
        (
            "other.test",
            &[CA_ED25519][..],
            X509Error::WrongName,
            Alert::BadCertificate,
        ),
    ] {
        let mut client = Tls::client(client_config(name, anchors, BOTH), random(1), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
        handshake(&mut client, &mut server);
        assert_eq!(client.error(), Some(TlsError::Certificate(why)));
        assert_eq!(server.error(), Some(TlsError::Received(alert)));
        assert!(!client.is_connected());
    }
}

/// A server whose certificate is right but whose key isn't the certificate's.
#[test]
fn a_server_without_the_certificates_key_is_refused() {
    let impostor = ed25519::SigningKey::from_seed(&[9; 32]);
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
    let mut server = Tls::server(server_config(&impostor, BOTH), random(2), buffers());
    handshake(&mut client, &mut server);
    assert_eq!(client.error(), Some(TlsError::Sent(Alert::DecryptError)));
    assert_eq!(server.error(), Some(TlsError::Received(Alert::DecryptError)));
}

/// Any one bit of anything the server sends, changed, and the client mustn't connect. Only the
/// legacy version in the first record's header is ignored, as RFC 8446 §5.1 says it has to be.
#[test]
fn every_bit_the_server_sends_matters() {
    let key = key();
    let mut length = 0;
    {
        let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
        server.receive(client.outgoing()).unwrap();
        length = length.max(server.outgoing().len());
        client.sent(usize::MAX);
    }
    assert!(length > 500, "the server sent {length}");
    for at in (0..length).filter(|at| !matches!(at, 1 | 2)) {
        for bit in [0x01, 0x80] {
            let mut client =
                Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
            let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
            let mut done = false;
            exchange(&mut client, &mut server, usize::MAX, &mut |data| {
                if !done && at < data.len() {
                    data[at] ^= bit;
                    done = true;
                }
            });
            // Either it failed, or it's waiting for bytes a changed length says are still to come.
            assert!(!client.is_connected(), "byte {at} ^ {bit:#x} went unnoticed");
        }
    }
}

#[test]
fn a_wrong_client_finished_is_refused() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
    server.receive(client.outgoing()).unwrap();
    client.sent(usize::MAX);
    client.receive(server.outgoing()).unwrap();
    server.sent(usize::MAX);
    assert!(client.is_connected());
    let mut finished = client.outgoing().to_vec();
    finished[10] ^= 1;
    let _ = server.receive(&finished);
    assert_eq!(server.error(), Some(TlsError::Sent(Alert::BadRecordMac)));
    assert!(!server.is_connected());
}

/// A Finished that's sealed properly but says the wrong thing, from either end, as only a peer with the
/// wrong idea of the handshake would send. Each end has to refuse the other's.
#[test]
fn a_finished_that_is_wrong_is_refused_by_either_end() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
    server.core.wrong_finished = true;
    handshake(&mut client, &mut server);
    assert_eq!(client.error(), Some(TlsError::Sent(Alert::DecryptError)));
    assert!(!client.is_connected());

    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
    client.core.wrong_finished = true;
    handshake(&mut client, &mut server);
    assert_eq!(server.error(), Some(TlsError::Sent(Alert::DecryptError)));
    assert!(!server.is_connected());
}

/// A byte at a time, and records as big as they come.
#[test]
fn pieces_of_any_size_and_whole_records() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(3), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(4), buffers());
    exchange(&mut client, &mut server, 1, &mut |_| {});
    assert!(client.is_connected() && server.is_connected());

    let mut big = Tls::server(
        server_config(&key, BOTH),
        random(5),
        Buffers {
            rx: vec![0; MAX_RECORD],
            tx: vec![0; 3 * MAX_RECORD],
            hs: vec![0; 4096],
        },
    );
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(6), buffers()).unwrap();
    handshake(&mut client, &mut big);
    let data: Vec<u8> = (0..40_000u32).map(|i| (i * 7) as u8).collect();
    let mut written = 0;
    while written < data.len() {
        written += big.write(&data[written..]).unwrap();
    }
    let mut got = Vec::new();
    let mut out = [0; 1000];
    for _ in 0..1000 {
        handshake(&mut client, &mut big);
        let count = client.read(&mut out).unwrap();
        got.extend_from_slice(&out[..count]);
        if got.len() == data.len() {
            break;
        }
    }
    assert_eq!(got, data);
}

#[test]
fn keys_move_on_in_both_directions() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(7), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(8), buffers());
    handshake(&mut client, &mut server);
    let mut out = [0; 16];
    for round in 0..3u8 {
        client.update_keys(round == 1).unwrap();
        client.write(&[round; 5]).unwrap();
        handshake(&mut client, &mut server);
        assert_eq!(server.read(&mut out), Ok(5));
        assert_eq!(out[..5], [round; 5]);
        server.update_keys(false).unwrap();
        server.write(&[round + 10; 3]).unwrap();
        handshake(&mut client, &mut server);
        assert_eq!(client.read(&mut out), Ok(3));
        assert_eq!(out[..3], [round + 10; 3]);
    }
    assert!(client.is_connected() && server.is_connected());
}

/// Writes until there's room for no more, and says how much that was.
fn fill(from: &mut Tls<'_>) -> usize {
    let mut total = 0;
    loop {
        match from.write(&[0x5a; 1000]).unwrap() {
            0 => return total,
            count => total += count,
        }
    }
}

/// Reads all there is of what `fill` wrote.
fn drain(to: &mut Tls<'_>) -> usize {
    let mut out = [0; 1000];
    let mut total = 0;
    loop {
        match to.read(&mut out).unwrap() {
            0 => return total,
            count => total += count,
        }
        assert!(out.iter().all(|byte| *byte == 0x5a));
        out.fill(0x5a);
    }
}

/// How many KeyUpdates there are in `records`, by their length, which nothing else here has.
fn key_updates(mut records: &[u8]) -> usize {
    let mut count = 0;
    while let [_, _, _, high, low, rest @ ..] = records {
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        count += usize::from(length == 4 + 1 + 1 + 16);
        records = &rest[length..];
    }
    count
}

/// A peer asks for this end's keys to move on while it's taking nothing: the first time there's room to answer, and
/// however often after that there's one answer owed, which goes before anything written later.
#[test]
fn a_key_update_asked_for_with_a_full_buffer_is_answered_once_there_is_room() {
    let key = key();
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(7), buffers()).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(8), buffers());
    handshake(&mut client, &mut server);
    let sent = fill(&mut client);
    let mut out = [0; 16];
    for round in 0..4u8 {
        server.update_keys(true).unwrap();
        server.write(&[round; 5]).unwrap();
        while pass(&mut server, &mut client, usize::MAX, &mut |_| {}) {}
        assert_eq!(client.read(&mut out), Ok(5), "after asking {} times", round + 1);
        assert_eq!(out[..5], [round; 5]);
    }
    assert_eq!(client.write(b"no room yet"), Ok(0));
    assert_eq!(key_updates(client.outgoing()), 1);
    // All of it goes, and with that there's room for the other.
    let data = client.outgoing().to_vec();
    client.sent(data.len());
    assert_eq!(key_updates(client.outgoing()), 1);
    assert_eq!(client.write(b"after"), Ok(5));
    let mut data = &data[..];
    let mut got = 0;
    while !data.is_empty() {
        data = &data[server.receive(data).unwrap()..];
        got += drain(&mut server);
    }
    assert_eq!(got, sent);
    handshake(&mut client, &mut server);
    assert_eq!(server.read(&mut out), Ok(5));
    assert_eq!(&out[..5], b"after");
    assert_eq!(server.write(b"and back"), Ok(8));
    handshake(&mut client, &mut server);
    assert_eq!(client.read(&mut out), Ok(8));
    assert!(client.outgoing().is_empty() && server.outgoing().is_empty());
}

/// close_notify always has room, whatever the peer's asked for and not taken.
#[test]
fn a_close_with_a_full_buffer_is_still_said() {
    let key = key();
    for asked in 0..3 {
        let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(7), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(8), buffers());
        handshake(&mut client, &mut server);
        let sent = fill(&mut client);
        for _ in 0..asked {
            server.update_keys(true).unwrap();
            while pass(&mut server, &mut client, usize::MAX, &mut |_| {}) {}
        }
        client.close();
        let mut got = 0;
        while pass(&mut client, &mut server, usize::MAX, &mut |_| {}) {
            got += drain(&mut server);
        }
        assert_eq!(got, sent);
        assert!(server.is_peer_closed(), "asked {asked} times");
    }
}

#[test]
fn a_message_too_big_for_its_buffer_fails_cleanly() {
    let key = key();
    let small = Buffers {
        rx: vec![0; MAX_RECORD],
        tx: vec![0; 4096],
        // Room for the ServerHello, and not for the certificate.
        hs: vec![0; 200],
    };
    let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), small).unwrap();
    let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
    handshake(&mut client, &mut server);
    assert_eq!(client.error(), Some(TlsError::TooBig));
    assert_eq!(server.error(), Some(TlsError::Received(Alert::InternalError)));
}

/// Garbage, and garbage made of real handshakes, at both ends: nothing may panic.
#[test]
fn garbage_never_panics() {
    let key = key();
    let mut state = 0x1234_5678u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let mut flight = Vec::new();
    let mut hello = Vec::new();
    {
        let client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
        hello.extend_from_slice(client.outgoing());
        server.receive(&hello).unwrap();
        flight.extend_from_slice(server.outgoing());
    }
    for round in 0..3000 {
        let source = if round % 2 == 0 { &flight } else { &hello };
        let mut data = source.clone();
        for _ in 0..1 + next() % 6 {
            let at = next() as usize % data.len();
            match next() % 3 {
                0 => data[at] = next() as u8,
                1 => data.truncate(at.max(1)),
                _ => data.insert(at, next() as u8),
            }
        }
        let mut client = Tls::client(client_config("peer.test", &[CA_ED25519], BOTH), random(1), buffers()).unwrap();
        let mut server = Tls::server(server_config(&key, BOTH), random(2), buffers());
        let _ = client.receive(&data);
        let _ = server.receive(&data);
        assert!(!client.is_connected() && !server.is_connected());
    }
}

#[test]
fn alpn_takes_the_servers_first_choice_the_client_offered() {
    let key = key();
    type Names = &'static [&'static [u8]];
    let cases: [(Names, Names, Option<&[u8]>); 3] = [
        (&[b"http/1.1", b"h2"], &[b"h2", b"http/1.1"], Some(b"h2")),
        (&[b"h2"], &[], None),
        (&[], &[b"h2"], None),
    ];
    for (offered, served, agreed) in cases {
        let mut config = client_config("peer.test", &[CA_ED25519], BOTH);
        config.alpn = offered;
        let mut client = Tls::client(config, random(1), buffers()).unwrap();
        let mut served_config = server_config(&key, BOTH);
        served_config.alpn = served;
        let mut server = Tls::server(served_config, random(2), buffers());
        handshake(&mut client, &mut server);
        assert!(
            client.is_connected() && server.is_connected(),
            "{:?} {:?}",
            client.error(),
            server.error()
        );
        assert_eq!((client.alpn(), server.alpn()), (agreed, agreed));
    }
    // A client offering only what the server doesn't speak is refused, as RFC 7301 §3.2 has it.
    let mut config = client_config("peer.test", &[CA_ED25519], BOTH);
    config.alpn = &[b"spdy/3"];
    let mut client = Tls::client(config, random(1), buffers()).unwrap();
    let mut served_config = server_config(&key, BOTH);
    served_config.alpn = &[b"h2"];
    let mut server = Tls::server(served_config, random(2), buffers());
    handshake(&mut client, &mut server);
    assert_eq!(server.error(), Some(TlsError::Sent(Alert::NoApplicationProtocol)));
    assert_eq!(client.error(), Some(TlsError::Received(Alert::NoApplicationProtocol)));
}

#[test]
fn an_alpn_answer_the_client_never_offered_is_refused() {
    // The answer's in EncryptedExtensions, out of reach of a meddler, so it's the checks themselves.
    let offered: &[&[u8]] = &[b"h2"];
    let answer = [0u8, 3, 2, b'h', b'3'];
    assert_eq!(
        check_alpn(Reader::new(&answer), offered),
        Err(TlsError::Sent(Alert::IllegalParameter))
    );
    let answer = [0u8, 3, 2, b'h', b'2'];
    assert_eq!(check_alpn(Reader::new(&answer), offered), Ok(&b"h2"[..]));
    // Two names in an answer, and an empty name offered.
    let answer = [0u8, 6, 2, b'h', b'2', 2, b'h', b'2'];
    assert!(check_alpn(Reader::new(&answer), offered).is_err());
    let hello = [0u8, 3, 0, 1, b'x'];
    assert_eq!(
        choose_alpn(Reader::new(&hello), &[b"h2"]),
        Err(TlsError::Sent(Alert::DecodeError))
    );
}
