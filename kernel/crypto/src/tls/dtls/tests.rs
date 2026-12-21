//! DTLS's two ends against each other, in memory, through a network that loses, repeats, reorders and
//! changes datagrams as a test says, with the clock in the test's hands. `kernel/crypto:openssl_test` and
//! `tests/net:dtls` hold each end to OpenSSL's.

extern crate std;

use super::*;
use crate::tls::{PSK_SUITES, Psk, ServerKey, TLS12_SUITES};
use crate::{ed25519, p256};
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

macro_rules! cert {
    ($name:literal) => {
        include_bytes!(concat!("../../../../../tools/net_peer/certs/", $name)).as_slice()
    };
}

const CA_ED25519: &[u8] = cert!("ca-ed25519.der");
const CA_P256: &[u8] = cert!("ca-p256.der");
const SERVER_ED25519: &[u8] = cert!("server-ed25519.der");
const SERVER_SEED: &[u8] = cert!("server-ed25519.seed");
const SERVER_P256: &[u8] = cert!("server-p256.der");
const INTER_P256: &[u8] = cert!("inter-p256.der");
const SERVER_P256_SCALAR: &[u8] = cert!("server-p256.scalar");
const ANCHORS: &[&[u8]] = &[CA_ED25519, CA_P256];
const PSK: Psk<'static> = Psk {
    identity: b"hermes",
    key: &[0x11; 16],
};
const SECRET: [u8; 32] = [0x5c; 32];
const PEER: &[u8] = b"10.0.2.15:4433";

type Conn<'a> = Dtls<'a, Vec<u8>>;

fn buffers() -> DtlsBuffers<Vec<u8>> {
    DtlsBuffers {
        hs: vec![0; 4096],
        flight: vec![0; 4096],
        tx: vec![0; 16384],
        app: vec![0; 4096],
    }
}

fn random(seed: u8) -> [u8; 64] {
    core::array::from_fn(|i| seed.wrapping_mul(29).wrapping_add(i as u8))
}

fn client_config(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", ANCHORS);
    config.cipher_suites = suites;
    config.psk = Some(PSK);
    config
}

fn server_config<'a>(key: ServerKey<'a>, suites: &'a [CipherSuite]) -> ServerConfig<'a> {
    let chain: &'static [&'static [u8]] = match key {
        ServerKey::Ed25519(_) => &[SERVER_ED25519],
        ServerKey::P256(_) => &[SERVER_P256, INTER_P256],
    };
    ServerConfig {
        certificate_chain: chain,
        key: Some(key),
        cipher_suites: suites,
        psks: core::slice::from_ref(&PSK),
        alpn: &[],
    }
}

/// Which way a datagram's going.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    ToServer,
    ToClient,
}

/// Both ends, the server made once a ClientHello with a good cookie comes, and the clock.
struct Pair<'a> {
    client: Conn<'a>,
    server: Option<Conn<'a>>,
    server_config: ServerConfig<'a>,
    dtls: DtlsConfig,
    now: u64,
    /// Every datagram so far, and which way.
    log: Vec<(Way, u64, Vec<u8>)>,
    /// HelloVerifyRequests sent.
    requests: usize,
}

impl<'a> Pair<'a> {
    fn new(client: ClientConfig<'a>, server: ServerConfig<'a>, dtls: DtlsConfig) -> Self {
        Self {
            client: Conn::client(client, dtls, random(1), buffers(), 0).unwrap(),
            server: None,
            server_config: server,
            dtls,
            now: 0,
            log: Vec::new(),
            requests: 0,
        }
    }

    /// What each end has to send, through `network`, which may drop, change, repeat or reorder what's in
    /// flight, until neither has more to say, the clock moving on to deadlines when nothing's moving.
    fn run(&mut self, network: &mut dyn FnMut(Way, usize, Vec<u8>) -> Vec<Vec<u8>>, until: u64) {
        let mut count = 0;
        while self.now <= until {
            assert!(count < 10_000, "they never stopped talking");
            let mut moved = false;
            let mut queue: VecDeque<(Way, Vec<u8>)> = VecDeque::new();
            let mut out = [0u8; 2048];
            while let Some(length) = self.client.next_datagram(&mut out) {
                queue.push_back((Way::ToServer, out[..length].to_vec()));
            }
            if let Some(server) = &mut self.server {
                while let Some(length) = server.next_datagram(&mut out) {
                    queue.push_back((Way::ToClient, out[..length].to_vec()));
                }
            }
            for (way, datagram) in queue {
                self.log.push((way, self.now, datagram.clone()));
                for mut datagram in network(way, count, datagram) {
                    moved = true;
                    match way {
                        Way::ToServer => self.deliver_to_server(&mut datagram),
                        Way::ToClient => {
                            let _ = self.client.receive(&mut datagram, self.now);
                        }
                    }
                }
                count += 1;
            }
            if moved {
                continue;
            }
            let deadlines = [
                self.client.deadline(),
                self.server.as_ref().and_then(|server| server.deadline()),
            ];
            let Some(next) = deadlines.into_iter().flatten().min() else {
                return;
            };
            self.now = self.now.max(next);
            let _ = self.client.on_timeout(self.now);
            if let Some(server) = &mut self.server {
                let _ = server.on_timeout(self.now);
            }
        }
    }

    /// A datagram for the server: to the stateless check until it's verified one, then to the server.
    fn deliver_to_server(&mut self, datagram: &mut [u8]) {
        if let Some(server) = &mut self.server {
            let _ = server.receive(datagram, self.now);
            return;
        }
        let mut answer = [0u8; 128];
        match check_hello(&SECRET, PEER, datagram, &mut answer) {
            Hello::Answer(length) => {
                self.requests += 1;
                let _ = self.client.receive(&mut answer[..length], self.now);
            }
            verified @ Hello::Verified { .. } => {
                let mut server = Conn::server(self.server_config, self.dtls, random(2), buffers(), verified).unwrap();
                let _ = server.receive(datagram, self.now);
                self.server = Some(server);
            }
            Hello::Ignore => {}
        }
    }

    fn server(&mut self) -> &mut Conn<'a> {
        self.server.as_mut().expect("a server")
    }

    fn connected(&self) -> bool {
        self.client.is_connected() && self.server.as_ref().is_some_and(|server| server.is_connected())
    }

    /// A datagram from the client, delivered, and read back by the server.
    fn talk(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        self.client.write(data).unwrap();
        self.run(&mut |_, _, datagram| vec![datagram], self.now);
        let mut out = [0u8; 2048];
        let length = self.server().read(&mut out).unwrap()?;
        Some(out[..length].to_vec())
    }
}

fn keys() -> (ed25519::SigningKey, p256::SigningKey) {
    (
        ed25519::SigningKey::from_seed(SERVER_SEED.try_into().unwrap()),
        p256::SigningKey::from_secret(SERVER_P256_SCALAR.try_into().unwrap()).unwrap(),
    )
}

fn deliver(_: Way, _: usize, datagram: Vec<u8>) -> Vec<Vec<u8>> {
    vec![datagram]
}

#[test]
fn each_suite_with_a_cookie_first() {
    let (ed, p256) = keys();
    for (key, suites) in [
        (ServerKey::Ed25519(&ed), TLS12_SUITES),
        (ServerKey::P256(&p256), TLS12_SUITES),
        (ServerKey::Ed25519(&ed), PSK_SUITES),
    ] {
        for suite in suites {
            let mut pair = Pair::new(
                client_config(core::slice::from_ref(suite)),
                server_config(key, suites),
                DtlsConfig::DEFAULT,
            );
            pair.run(&mut deliver, 0);
            assert!(
                pair.connected(),
                "{suite:?}: {:?} {:?}",
                pair.client.error(),
                pair.server().error()
            );
            assert_eq!(pair.requests, 1);
            assert_eq!(pair.client.suite(), Some(*suite));
            assert_eq!(pair.now, 0, "nothing had to wait");
            assert_eq!(pair.talk(b"to the server").as_deref(), Some(&b"to the server"[..]));
            pair.server().write(b"and back").unwrap();
            pair.run(&mut deliver, 0);
            let mut out = [0; 64];
            assert_eq!(pair.client.read(&mut out), Ok(Some(8)));
            assert_eq!(&out[..8], b"and back");
            assert_eq!(pair.client.read(&mut out), Ok(None));
            pair.client.close();
            pair.run(&mut deliver, 0);
            assert!(pair.server().is_peer_closed());
        }
    }
}

/// Datagrams of 200 bytes: the chain and the rest in fragments, put back together, each sealed apart.
#[test]
fn small_datagrams_carry_messages_in_fragments() {
    let (_, p256) = keys();
    let dtls = DtlsConfig {
        max_datagram: 200,
        ..DtlsConfig::DEFAULT
    };
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::P256(&p256), TLS12_SUITES),
        dtls,
    );
    let mut most = 0;
    pair.run(
        &mut |_, _, datagram| {
            most = most.max(datagram.len());
            vec![datagram]
        },
        0,
    );
    assert!(pair.connected());
    assert!(most <= 200, "{most}");
    let flight = pair.log.iter().filter(|(way, _, _)| *way == Way::ToClient).count();
    assert!(flight > 8, "the server's flight took only {flight} datagrams");
    assert_eq!(pair.talk(&[7; 150]).as_deref(), Some(&[7; 150][..]));
    assert_eq!(pair.client.write(&[7; 190]), Err(TlsError::TooBig));
}

/// Each datagram of the handshake lost in turn: the flights go again, and it connects.
#[test]
fn any_one_datagram_lost_is_sent_again() {
    let (ed, _) = keys();
    let dtls = DtlsConfig {
        max_datagram: 300,
        ..DtlsConfig::DEFAULT
    };
    let total = {
        let mut pair = Pair::new(
            client_config(TLS12_SUITES),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            dtls,
        );
        pair.run(&mut deliver, 0);
        pair.log.len()
    };
    for lost in 0..total {
        let mut pair = Pair::new(
            client_config(TLS12_SUITES),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            dtls,
        );
        pair.run(
            &mut |_, index, datagram| if index == lost { vec![] } else { vec![datagram] },
            100_000,
        );
        assert!(pair.connected(), "datagram {lost} lost: {:?}", pair.client.error());
        assert!(pair.now >= 1000, "datagram {lost} lost, and nothing waited");
        assert_eq!(pair.talk(b"after").as_deref(), Some(&b"after"[..]));
    }
}

/// The server's last flight lost: the client sends its own again on its timer, and the server, seeing
/// it, sends its last again at once, having no timer of its own for it.
#[test]
fn the_last_flight_lost_is_sent_again_when_the_peer_repeats_itself() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    let mut dropped = false;
    pair.run(
        &mut |way, _, datagram| {
            // The server's ChangeCipherSpec and Finished, once.
            if way == Way::ToClient && datagram[0] == CONTENT_CHANGE_CIPHER_SPEC && !dropped {
                dropped = true;
                return vec![];
            }
            vec![datagram]
        },
        10_000,
    );
    assert!(dropped && pair.connected());
    assert_eq!(pair.now, 1000, "the client's timer, once");
    assert!(pair.server().deadline().is_none());
}

/// Nothing comes back: the hello goes again after 1, 2 and 4 seconds, and then the handshake fails
/// rather than wait 16 when the most is 8.
#[test]
fn the_timeout_doubles_and_the_handshake_gives_up() {
    let (ed, _) = keys();
    let dtls = DtlsConfig {
        handshake_timeout_min_ms: 1000,
        handshake_timeout_max_ms: 8000,
        ..DtlsConfig::DEFAULT
    };
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        dtls,
    );
    pair.run(&mut |_, _, _| vec![], 100_000);
    let times: Vec<u64> = pair.log.iter().map(|(_, at, _)| *at).collect();
    assert_eq!(times, [0, 1000, 3000, 7000]);
    assert_eq!(pair.client.error(), Some(TlsError::TimedOut));
    assert_eq!(pair.now, 15_000);
}

/// Datagrams repeated and reversed, and records changed: each record is taken once, whatever order it
/// comes in, and one that's been changed is dropped without the connection ending.
#[test]
fn records_are_taken_once_and_only_if_authentic() {
    let (ed, _) = keys();
    for suite in TLS12_SUITES {
        let mut pair = Pair::new(
            client_config(core::slice::from_ref(suite)),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            DtlsConfig::DEFAULT,
        );
        // Every datagram of the handshake twice.
        pair.run(&mut |_, _, datagram| vec![datagram.clone(), datagram], 0);
        assert!(pair.connected());
        let mut records = Vec::new();
        for index in 0..5u8 {
            pair.client.write(&[index; 10]).unwrap();
            let mut out = [0; 256];
            let length = pair.client.next_datagram(&mut out).unwrap();
            records.push(out[..length].to_vec());
        }
        // In reverse, then all again: five, once each.
        for record in records.iter().rev().chain(&records) {
            pair.server().receive(&mut record.clone(), 0).unwrap();
        }
        let mut got = Vec::new();
        let mut out = [0; 64];
        while let Some(length) = pair.server().read(&mut out).unwrap() {
            got.push(out[..length].to_vec());
        }
        assert_eq!(got, (0..5u8).rev().map(|index| vec![index; 10]).collect::<Vec<_>>());
        // Any bit of a record changed: dropped, and the connection's as it was.
        pair.client.write(b"changed").unwrap();
        let mut out = [0; 256];
        let length = pair.client.next_datagram(&mut out).unwrap();
        for bit in 0..length * 8 {
            let mut changed = out[..length].to_vec();
            changed[bit / 8] ^= 1 << (bit % 8);
            let _ = pair.server().receive(&mut changed, 0);
            let mut read = [0; 64];
            assert_eq!(pair.server().read(&mut read), Ok(None), "{suite:?}: bit {bit}");
        }
        assert!(pair.server().is_connected());
        pair.server().receive(&mut out[..length], 0).unwrap();
        let mut read = [0; 64];
        assert_eq!(pair.server().read(&mut read), Ok(Some(7)));
    }
}

/// A record sealed by the client's keys, of the epoch and sequence number given.
fn sealed(client: &Conn<'_>, epoch: u16, sequence: u64, content: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Out {
        buffer: vec![0u8; 512],
        length: 0,
        open: None,
    };
    out.record(
        512,
        epoch,
        sequence,
        client.sender.keys.as_ref(),
        content,
        data.len(),
        |o| o.copy_from_slice(data),
    )
    .unwrap();
    out.buffer[2..out.length].to_vec()
}

/// A record of another epoch, though sealed by the right keys, is dropped; so is one older than the
/// window, though never seen.
#[test]
fn epochs_and_the_window_are_kept_to() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    pair.run(&mut deliver, 0);
    let mut out = [0; 64];
    for (epoch, sequence, taken) in [
        (2, 100, false),
        (1, 200, true),
        (1, 137, true),
        (1, 137, false),
        (1, 136, false),
        (1, 199, true),
    ] {
        let mut record = sealed(&pair.client, epoch, sequence, CONTENT_APPLICATION_DATA, b"seq");
        pair.server().receive(&mut record, 0).unwrap();
        let read = pair.server().read(&mut out).unwrap();
        assert_eq!(read.is_some(), taken, "epoch {epoch}, sequence {sequence}");
    }
    // The epoch and the sequence number are authenticated: a record said to be of another doesn't open.
    let mut relabelled = sealed(&pair.client, 2, 300, CONTENT_APPLICATION_DATA, b"seq");
    relabelled[4] = 1;
    pair.server().receive(&mut relabelled, 0).unwrap();
    assert_eq!(pair.server().read(&mut out), Ok(None));
    let mut renumbered = sealed(&pair.client, 1, 301, CONTENT_APPLICATION_DATA, b"seq");
    renumbered[10] ^= 2;
    pair.server().receive(&mut renumbered, 0).unwrap();
    assert_eq!(pair.server().read(&mut out), Ok(None));
    let mut good = sealed(&pair.client, 1, 301, CONTENT_APPLICATION_DATA, b"seq");
    pair.server().receive(&mut good, 0).unwrap();
    assert_eq!(pair.server().read(&mut out), Ok(Some(3)));
}

/// The client's last flight, with application data sealed where its Finished should be: dropped, and
/// the server never connects on it.
#[test]
fn nothing_is_taken_before_the_finished() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    let mut held = Vec::new();
    pair.run(
        &mut |way, _, datagram| {
            // The client's key exchange, ChangeCipherSpec and Finished, kept back.
            if way == Way::ToServer && datagram[0] == CONTENT_HANDSHAKE && datagram[RECORD_HEADER] == 16 {
                held.push(datagram);
                return vec![];
            }
            vec![datagram]
        },
        0,
    );
    assert_eq!(held.len(), 1);
    let flight = &held[0];
    // Its records: the key exchange, ChangeCipherSpec, and the Finished, the first of epoch 1.
    let mut at = 0;
    let mut records = Vec::new();
    while at < flight.len() {
        let length = usize::from(u16::from_be_bytes([flight[at + 11], flight[at + 12]]));
        records.push(flight[at..at + RECORD_HEADER + length].to_vec());
        at += RECORD_HEADER + length;
    }
    assert_eq!(records.len(), 3);
    let early = sealed(&pair.client, 1, 0, CONTENT_APPLICATION_DATA, b"too early");
    let mut datagram = [records[0].clone(), records[1].clone(), early].concat();
    pair.server().receive(&mut datagram, 0).unwrap();
    let mut out = [0; 64];
    assert_eq!(pair.server().read(&mut out), Ok(None));
    assert!(!pair.server().is_connected());
}

#[test]
fn a_finished_that_is_wrong_is_refused_by_either_end() {
    let (ed, _) = keys();
    for wrong_client in [true, false] {
        let mut pair = Pair::new(
            client_config(TLS12_SUITES),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            DtlsConfig::DEFAULT,
        );
        if wrong_client {
            pair.client.break_finished();
            pair.run(&mut deliver, 0);
            assert_eq!(pair.server().error(), Some(TlsError::Sent(Alert::DecryptError)));
            // The server's alert is in the clear, as it has no keys of its own yet: the client hears it, and
            // it ends nothing, as anyone's could; the client gives up when its timer does.
            assert_eq!(pair.client.heard_alert(), Some(Alert::DecryptError));
            assert_eq!(pair.client.error(), None);
            pair.run(&mut deliver, 1_000_000);
            assert_eq!(pair.client.error(), Some(TlsError::TimedOut));
        } else {
            // Until the client's key exchange, which is held back while the server's Finished is made
            // wrong, and then comes again on the client's timer.
            let mut held = true;
            pair.run(
                &mut |way, _, datagram| {
                    if held && way == Way::ToServer && datagram[RECORD_HEADER] == 16 {
                        return vec![];
                    }
                    vec![datagram]
                },
                0,
            );
            held = false;
            let _ = held;
            pair.server().break_finished();
            pair.run(&mut deliver, 10_000);
            assert_eq!(pair.client.error(), Some(TlsError::Sent(Alert::DecryptError)));
        }
        assert!(!pair.connected());
    }
}

/// The cookie is the peer's and the hello's: another address, or any other hello, gets a request.
#[test]
fn a_cookie_is_for_one_peer_and_one_hello() {
    let client = Conn::client(
        client_config(TLS12_SUITES),
        DtlsConfig::DEFAULT,
        random(1),
        buffers(),
        0,
    )
    .unwrap();
    let mut client = client;
    let mut first = [0; 1024];
    let length = client.next_datagram(&mut first).unwrap();
    let mut answer = [0; 128];
    let Hello::Answer(answer_length) = check_hello(&SECRET, PEER, &first[..length], &mut answer) else {
        panic!("no cookie, and no request");
    };
    assert_eq!(answer[..3], [22, 0xfe, 0xff]);
    // The request keeps the hello's record sequence number and message_seq.
    assert_eq!(answer[5..11], first[5..11]);
    client.receive(&mut answer[..answer_length], 0).unwrap();
    let mut second = [0; 1024];
    let length = client.next_datagram(&mut second).unwrap();
    let second = &second[..length];
    assert_eq!(
        check_hello(&SECRET, PEER, second, &mut answer),
        Hello::Verified {
            message_seq: 1,
            record_seq: 1
        }
    );
    assert!(matches!(
        check_hello(&SECRET, b"10.0.2.16:4433", second, &mut answer),
        Hello::Answer(_)
    ));
    assert!(matches!(
        check_hello(&[0x5d; 32], PEER, second, &mut answer),
        Hello::Answer(_)
    ));
    // Any byte of the hello after the record's header changed, and the cookie's not for it.
    for at in RECORD_HEADER + HANDSHAKE_HEADER..second.len() {
        let mut changed = second.to_vec();
        changed[at] ^= 0x10;
        assert_ne!(
            check_hello(&SECRET, PEER, &changed, &mut answer),
            Hello::Verified {
                message_seq: 1,
                record_seq: 1
            },
            "byte {at}"
        );
    }
    assert_eq!(check_hello(&SECRET, PEER, &second[..20], &mut answer), Hello::Ignore);
    assert_eq!(check_hello(&SECRET, PEER, b"", &mut answer), Hello::Ignore);
}

#[test]
fn the_window_slides() {
    let mut window = Window::default();
    assert!(window.fresh(0));
    window.mark(0);
    assert!(!window.fresh(0));
    window.mark(70);
    assert!(!window.fresh(6), "fell out of the window");
    assert!(window.fresh(7) && window.fresh(69) && !window.fresh(70) && window.fresh(71));
    window.mark(7);
    assert!(!window.fresh(7));
    window.mark(1000);
    assert!(!window.fresh(70) && window.fresh(999) && window.fresh(937) && !window.fresh(936));
}

/// Garbage at both ends, and garbage made of real datagrams: nothing may panic, and nothing connects.
#[test]
fn garbage_never_panics() {
    let (ed, _) = keys();
    let mut state = 0x2468_ace1u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let real = {
        let mut pair = Pair::new(
            client_config(TLS12_SUITES),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            DtlsConfig::DEFAULT,
        );
        pair.run(&mut deliver, 0);
        pair.log
            .iter()
            .map(|(_, _, datagram)| datagram.clone())
            .collect::<Vec<_>>()
    };
    for round in 0..3000 {
        let mut data = real[round % real.len()].clone();
        for _ in 0..1 + next() % 6 {
            let at = next() as usize % data.len().max(1);
            match next() % 3 {
                0 if !data.is_empty() => data[at] = next() as u8,
                1 => data.truncate(at.max(1)),
                _ => data.insert(at.min(data.len()), next() as u8),
            }
        }
        let mut client = Conn::client(
            client_config(TLS12_SUITES),
            DtlsConfig::DEFAULT,
            random(1),
            buffers(),
            0,
        )
        .unwrap();
        let _ = client.receive(&mut data.clone(), 0);
        let mut answer = [0; 128];
        if let verified @ Hello::Verified { .. } = check_hello(&SECRET, PEER, &data, &mut answer) {
            let config = server_config(ServerKey::Ed25519(&ed), TLS12_SUITES);
            let mut server = Conn::server(config, DtlsConfig::DEFAULT, random(2), buffers(), verified).unwrap();
            let _ = server.receive(&mut data.clone(), 0);
            assert!(!server.is_connected());
        }
        assert!(!client.is_connected());
    }
}

/// A record in the clear, of epoch 0: what anyone on the path can send.
fn clear(content: u8, sequence: u64, body: &[u8]) -> Vec<u8> {
    let mut record = vec![content, 0xfe, 0xfd, 0, 0];
    record.extend_from_slice(&sequence.to_be_bytes()[2..]);
    record.extend_from_slice(&(body.len() as u16).to_be_bytes());
    record.extend_from_slice(body);
    record
}

/// A handshake fragment: its header, then `data`.
fn fragment(kind: u8, length: u32, seq: u16, offset: u32, data: &[u8]) -> Vec<u8> {
    [
        &[kind][..],
        &length.to_be_bytes()[1..],
        &seq.to_be_bytes(),
        &offset.to_be_bytes()[1..],
        &(data.len() as u32).to_be_bytes()[1..],
        data,
    ]
    .concat()
}

/// The records of a datagram.
fn records(datagram: &[u8]) -> Vec<Vec<u8>> {
    let mut at = 0;
    let mut out = Vec::new();
    while at + RECORD_HEADER <= datagram.len() {
        let length = usize::from(u16::from_be_bytes([datagram[at + 11], datagram[at + 12]]));
        out.push(datagram[at..at + RECORD_HEADER + length].to_vec());
        at += RECORD_HEADER + length;
    }
    out
}

type When = fn(Way, &[u8]) -> bool;

fn server_hello(way: Way, datagram: &[u8]) -> bool {
    way == Way::ToClient && datagram[RECORD_HEADER] == 2
}

fn server_ccs(way: Way, datagram: &[u8]) -> bool {
    way == Way::ToClient && datagram[0] == CONTENT_CHANGE_CIPHER_SPEC
}

fn client_flight(way: Way, datagram: &[u8]) -> bool {
    way == Way::ToServer && datagram[RECORD_HEADER] == 16
}

/// What anyone on the path can send in the clear mid-handshake, each just before the datagram `when` picks:
/// none of it may end the handshake, which has to finish without a timeout.
#[test]
fn nothing_in_the_clear_ends_a_handshake() {
    let (ed, _) = keys();
    let hello_verify = [[0xfe, 0xff, 32].as_slice(), &[7; 32]].concat();
    let cases: Vec<(&str, When, Vec<u8>)> = vec![
        (
            "a fatal alert to the client",
            server_hello,
            clear(CONTENT_ALERT, 900, &[2, 40]),
        ),
        (
            "a fatal alert to the server",
            client_flight,
            clear(CONTENT_ALERT, 900, &[2, 40]),
        ),
        (
            "a malformed alert",
            server_hello,
            clear(CONTENT_ALERT, 900, &[2, 40, 1]),
        ),
        (
            "a fragment past its message's end",
            server_hello,
            clear(CONTENT_HANDSHAKE, 900, &fragment(2, 10, 1, 5, &[0; 10])),
        ),
        (
            "a message longer than there's room for",
            server_hello,
            clear(CONTENT_HANDSHAKE, 900, &fragment(2, 100_000, 1, 0, &[0; 4])),
        ),
        (
            "a first fragment of another length than the real one's",
            server_hello,
            clear(CONTENT_HANDSHAKE, 900, &fragment(2, 500, 1, 0, &[0; 4])),
        ),
        (
            "a HelloVerifyRequest when none's wanted",
            server_ccs,
            clear(CONTENT_HANDSHAKE, 900, &fragment(3, 35, 5, 0, &hello_verify)),
        ),
        (
            "a Finished in the clear while the ChangeCipherSpec is waited for",
            server_ccs,
            clear(CONTENT_HANDSHAKE, 900, &fragment(20, 12, 5, 0, &[0; 12])),
        ),
        (
            "a record numbered as late as can be",
            server_hello,
            clear(CONTENT_ALERT, (1 << 48) - 1, &[1, 0]),
        ),
    ];
    for (what, when, forged) in cases {
        let mut pair = Pair::new(
            client_config(TLS12_SUITES),
            server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
            DtlsConfig::DEFAULT,
        );
        let mut injected = false;
        pair.run(
            &mut |way, _, datagram| {
                if !injected && when(way, &datagram) {
                    injected = true;
                    return vec![forged.clone(), datagram];
                }
                vec![datagram]
            },
            0,
        );
        assert!(injected, "{what}: never sent");
        assert!(
            pair.connected(),
            "{what}: {:?} {:?}",
            pair.client.error(),
            pair.server().error()
        );
        assert_eq!(pair.now, 0, "{what}: it took a timeout");
        assert_eq!(pair.talk(b"after").as_deref(), Some(&b"after"[..]), "{what}");
    }
    // And the server waiting for the client's ChangeCipherSpec, with a Finished in the clear between the
    // client's key exchange and it, in the same datagram.
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    pair.run(
        &mut |way, _, datagram| {
            if client_flight(way, &datagram) {
                let mut parts = records(&datagram);
                parts.insert(1, clear(CONTENT_HANDSHAKE, 901, &fragment(20, 12, 3, 0, &[0; 12])));
                return vec![parts.concat()];
            }
            vec![datagram]
        },
        0,
    );
    assert!(pair.connected(), "{:?}", pair.server().error());
    assert_eq!(pair.now, 0);
}

/// A record of the next epoch, forged with a number far ahead, doesn't open, and doesn't move the window:
/// the peer's real records after it are still taken.
#[test]
fn a_forged_record_takes_no_number() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    pair.run(&mut deliver, 0);
    let mut forged = sealed(&pair.client, 1, 1000, CONTENT_APPLICATION_DATA, b"forged");
    *forged.last_mut().unwrap() ^= 1;
    pair.server().receive(&mut forged, 0).unwrap();
    // The record with the number the forgery had, and one well behind it: both the client's own.
    for sequence in [1000, 990] {
        let mut real = sealed(&pair.client, 1, sequence, CONTENT_APPLICATION_DATA, b"real");
        pair.server().receive(&mut real, 0).unwrap();
        let mut out = [0; 16];
        assert_eq!(pair.server().read(&mut out), Ok(Some(4)), "sequence {sequence}");
    }
}

/// The epoch is authenticated: a record sealed in epoch 1 doesn't open as another epoch's, whatever its
/// header says, and opens as its own.
#[test]
fn the_epoch_is_in_what_is_sealed() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    pair.run(&mut deliver, 0);
    let record = sealed(&pair.client, 1, 77, CONTENT_APPLICATION_DATA, b"epoch");
    let keys = pair.server().read_keys.as_ref().unwrap();
    for (epoch, opens) in [(1u64, true), (2, false), (0, false)] {
        let mut body = record[RECORD_HEADER..].to_vec();
        let full = epoch << 48 | 77;
        let opened = keys.open(full, CONTENT_APPLICATION_DATA, DTLS12, &mut body).is_ok();
        assert_eq!(opened, opens, "epoch {epoch}");
    }
}

/// A message half put together in the clear is forgotten when the epoch changes, so its other half can't
/// come with keys. Nothing in the clear is taken while the ChangeCipherSpec is due, so the half is put in
/// by hand here, as if it had come just before; then the ChangeCipherSpec alone, and the real Finished.
#[test]
fn a_change_of_epoch_forgets_a_message_half_made() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    let mut held = Vec::new();
    pair.run(
        &mut |way, _, datagram| {
            if server_ccs(way, &datagram) {
                held = datagram;
                return vec![];
            }
            vec![datagram]
        },
        0,
    );
    assert!(!held.is_empty() && pair.client.engine.wants_change_cipher_spec());
    let parts = records(&held);
    // Half of a "Finished" of the number the real one has.
    pair.client.hs_seq = Some(5);
    pair.client.hs[..6].copy_from_slice(&[20, 0, 0, 12, 0, 5]);
    pair.client.pieces[0] = (0, 6);
    pair.client.piece_count = 1;
    pair.client.receive(&mut parts[0].clone(), 0).unwrap();
    assert_eq!(pair.client.read_epoch, 1);
    assert_eq!((pair.client.hs_seq, pair.client.piece_count), (None, 0));
    pair.client.receive(&mut parts[1..].concat(), 0).unwrap();
    assert!(pair.connected(), "{:?}", pair.client.error());
}

/// The peer's last flight coming again, many times over, sends this end's again once a timer's period.
#[test]
fn a_flight_comes_again_at_most_once_a_period() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    // Up to the client's last flight, which the server never gets.
    pair.run(
        &mut |way, _, datagram| {
            if client_flight(way, &datagram) {
                return vec![];
            }
            vec![datagram]
        },
        0,
    );
    // The server's hello flight, again and again at once, as if it had been sent again many times.
    let again = pair
        .log
        .iter()
        .find(|(way, _, datagram)| server_hello(*way, datagram))
        .map(|(_, _, datagram)| datagram.clone())
        .unwrap();
    let mut out = [0u8; 2048];
    let mut sent = |client: &mut Conn<'_>| {
        let mut count = 0;
        while client.next_datagram(&mut out).is_some() {
            count += 1;
        }
        count
    };
    sent(&mut pair.client);
    let period = u64::from(pair.client.timeout_ms);
    for _ in 0..20 {
        pair.client.receive(&mut again.clone(), 100).unwrap();
    }
    assert_eq!(sent(&mut pair.client), 1, "sent again more than once in one period");
    pair.client.receive(&mut again.clone(), 100 + period - 1).unwrap();
    assert_eq!(sent(&mut pair.client), 0);
    pair.client.receive(&mut again.clone(), 100 + period).unwrap();
    assert_eq!(sent(&mut pair.client), 1, "not sent again after a period");
}

/// A ClientHello's message_seq past what a client's can be, or a record number that leaves the server's no
/// room, and there's no answer.
#[test]
fn hellos_numbered_too_far_are_not_answered() {
    let mut client = Conn::client(
        client_config(TLS12_SUITES),
        DtlsConfig::DEFAULT,
        random(1),
        buffers(),
        0,
    )
    .unwrap();
    let mut hello = [0; 1024];
    let length = client.next_datagram(&mut hello).unwrap();
    let mut answer = [0; 128];
    assert!(matches!(
        check_hello(&SECRET, PEER, &hello[..length], &mut answer),
        Hello::Answer(_)
    ));
    let mut far = hello[..length].to_vec();
    far[RECORD_HEADER + 4..RECORD_HEADER + 6].copy_from_slice(&(MAX_HELLO_SEQ + 1).to_be_bytes());
    assert_eq!(check_hello(&SECRET, PEER, &far, &mut answer), Hello::Ignore);
    let mut late = hello[..length].to_vec();
    late[5..11].copy_from_slice(&[0xff; 6]);
    assert_eq!(check_hello(&SECRET, PEER, &late, &mut answer), Hello::Ignore);
    late[10] = 0xfd;
    assert!(matches!(
        check_hello(&SECRET, PEER, &late, &mut answer),
        Hello::Answer(_)
    ));
    // A verified hello whose number would leave the server's records nowhere to go is refused all the same.
    let verified = Hello::Verified {
        message_seq: 1,
        record_seq: (1 << 48) - 1,
    };
    let (ed, _) = keys();
    let config = server_config(ServerKey::Ed25519(&ed), TLS12_SUITES);
    assert!(Conn::server(config, DtlsConfig::DEFAULT, random(2), buffers(), verified).is_err());
}

/// DTLS's renegotiation, as mbedTLS has it: a server that's done drops a new ClientHello without a word,
/// and a client answers a HelloRequest with the no_renegotiation warning. Neither ends the connection.
#[test]
fn renegotiation_in_dtls() {
    let (ed, _) = keys();
    let mut pair = Pair::new(
        client_config(TLS12_SUITES),
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        DtlsConfig::DEFAULT,
    );
    pair.run(&mut deliver, 0);
    // A ClientHello, sealed, with the next message_seq: dropped, and nothing goes back.
    let hello = fragment(1, 4, 4, 0, &[1, 2, 3, 4]);
    let mut record = sealed(&pair.client, 1, 50, CONTENT_HANDSHAKE, &hello);
    pair.server().receive(&mut record, 0).unwrap();
    assert!(pair.server().is_connected());
    let mut out = [0u8; 256];
    assert_eq!(pair.server().next_datagram(&mut out), None);
    // A HelloRequest from the server, sealed with its keys: a warning back.
    let request = fragment(0, 0, 6, 0, &[]);
    let mut buffer = Out {
        buffer: vec![0u8; 256],
        length: 0,
        open: None,
    };
    let server = pair.server.as_ref().unwrap();
    buffer
        .record(
            256,
            1,
            50,
            server.sender.keys.as_ref(),
            CONTENT_HANDSHAKE,
            request.len(),
            |o| o.copy_from_slice(&request),
        )
        .unwrap();
    let mut record = buffer.buffer[2..buffer.length].to_vec();
    pair.client.receive(&mut record, 0).unwrap();
    let length = pair.client.next_datagram(&mut out).unwrap();
    assert_eq!(out[0], CONTENT_ALERT);
    assert!(length > RECORD_HEADER);
    assert!(pair.connected());
    assert_eq!(pair.talk(b"still").as_deref(), Some(&b"still"[..]));
}
