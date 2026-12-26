//! A `TlsStream` whose peer isn't reading, with both ends in this image on loopback. What the peer has said is had all the
//! same, and what's still to go to it does once it reads.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::sync::atomic::{AtomicUsize, Ordering};
use hermes::crypto::ed25519::SigningKey;
use hermes::net::socket::{SocketError, TcpListener, TcpStream};
use hermes::net::tls::{ClientConfig, ServerConfig, TlsStream, TlsStreamError};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, uptime_millis};
use hermes_test_certs::{ANCHORS, SERVER_ED25519, SERVER_ED25519_SEED};

/// However slow the machine's being. It's what a test fails after.
const LONG: Timeout = Timeout::from_millis(60_000);
const SOON: Timeout = Timeout::from_millis(200);
const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);

static SERVER_CHAIN: &[&[u8]] = &[SERVER_ED25519];
static READY: Semaphore = Semaphore::new(0, 1);
/// The server may read now, as many bytes as `SENT`.
static READ: Semaphore = Semaphore::new(0, 1);
static SENT: AtomicUsize = AtomicUsize::new(0);

/// The byte at `at` of what the client sends.
fn sent_at(at: usize) -> u8 {
    (at % 251) as u8
}

/// Whether time ran out. After a pause of the host's there may be none left to wait for, which is `WouldBlock`.
fn is_timeout(error: TlsStreamError) -> bool {
    matches!(
        error,
        TlsStreamError::Socket(SocketError::TimedOut | SocketError::WouldBlock)
    )
}

fn server() {
    let listener = TcpListener::bind(SERVER, 1).unwrap();
    READY.give();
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
    // Which the client has to answer, though this end takes nothing.
    stream.update_keys(true, LONG).unwrap();
    stream.write_all(b"read me first", LONG).unwrap();
    READ.take(LONG).unwrap();
    // By when the client's waiting for the answer.
    hermes::thread::sleep(300);
    let mut buffer = [0; 2048];
    let mut heard = 0;
    while heard < SENT.load(Ordering::Acquire) {
        let count = stream.read(&mut buffer, LONG).unwrap();
        assert_ne!(count, 0, "the client went away");
        for (at, byte) in buffer[..count].iter().enumerate() {
            assert_eq!(*byte, sent_at(heard + at), "at {}", heard + at);
        }
        heard += count;
    }
    stream.write_all(b"that's all of it", LONG).unwrap();
    assert_eq!(stream.read(&mut buffer, LONG), Ok(0));
}

hermes::thread!(SERVER_THREAD, stack = 65536, priority = 12, server);

hermes::ktest! {
    fn what_has_come_is_had_while_the_peer_reads_nothing() {
        SERVER_THREAD.start();
        READY.take(LONG).unwrap();
        let tcp = TcpStream::connect(SERVER, LONG).unwrap();
        let config = ClientConfig::new("peer.test", ANCHORS);
        let mut stream = TlsStream::client(tcp, config, LONG).unwrap();
        // Until TCP takes no more, with some of a record still to go.
        let mut sent = 0;
        loop {
            let chunk: [u8; 5000] = core::array::from_fn(|at| sent_at(sent + at));
            match stream.write(&chunk, SOON) {
                Ok(count) => sent += count,
                Err(error) => {
                    assert!(is_timeout(error), "{error:?}");
                    break;
                }
            }
        }
        SENT.store(sent, Ordering::Release);
        let mut heard = [0; 64];
        let count = stream
            .read(&mut heard, Timeout::from_millis(20_000))
            .expect("what's come waits for what's still to go");
        assert_eq!(heard[..count], *b"read me first");

        // With nothing more to have, it's the time it was given and not that twice.
        let start = uptime_millis();
        let error = stream.read(&mut heard, Timeout::from_millis(1000)).unwrap_err();
        let took = uptime_millis() - start;
        assert!(is_timeout(error), "{error:?}");
        assert!(took >= 1000, "{took} ms");
        // Only the simulator's time is this end's alone. In QEMU the host's pauses are in it.
        assert!(took <= 1010 || !cfg!(target_os = "linux"), "{took} ms");
        assert_eq!(stream.read(&mut heard, Timeout::NoWait), Err(TlsStreamError::Socket(SocketError::WouldBlock)));

        // The peer answers what was still to go, which goes while its answer's waited for.
        READ.give();
        let count = stream.read(&mut heard, LONG).unwrap();
        assert_eq!(heard[..count], *b"that's all of it");
        stream.close(LONG).unwrap();
        SERVER_THREAD.join();
    }
}

hermes::ktest_main!("net_tls_stream");
