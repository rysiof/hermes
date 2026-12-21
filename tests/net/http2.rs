//! HTTP/2 against curl (libcurl's nghttp2) and Python's h2, through QEMU's slirp: the image's server by prior
//! knowledge and over TLS with ALPN, for curl fetching several paths at once on one connection and posting a body,
//! and for h2 holding it to a small window, pinging it and sending it a malformed request; then the image's
//! client of h2's servers, by prior knowledge and over TLS, several requests at once and a body held to h2's small
//! window. Each end checks what the other sent. See DESIGN.md §7.79.
#![no_std]
#![no_main]

use hermes::net::http2::{self, Client, ErrorCode, Response, Responses, Service};
use hermes::net::socket::TcpListener;
use hermes::net::tls::{BOTH_VERSIONS, ClientConfig, ServerConfig, ServerKey, TlsStream};
use hermes::println;
use hermes::sync::Semaphore;

include!("common.rs");

use hermes_test_certs::{ANCHORS, SERVER_ED25519, SERVER_ED25519_SEED};

fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A request as the server's heard it so far, and its response's body as far as it's gone.
#[derive(Clone, Copy)]
struct Exchange {
    stream: u32,
    post: bool,
    /// What `/bytes/<length>/<seed>` asked for.
    length: usize,
    seed: u32,
    received: usize,
    crc: u32,
    /// The response's body: the stream of bytes, or the answer to a POST.
    generator: Stream,
    generated: usize,
    answer: [u8; 24],
    answer_length: usize,
}

const NONE: Exchange = Exchange {
    stream: 0,
    post: false,
    length: 0,
    seed: 0,
    received: 0,
    crc: 0,
    generator: Stream(1),
    generated: 0,
    answer: [0; 24],
    answer_length: 0,
};

/// Answers `/bytes/<length>/<seed>` with that stream, and a POST with `<length> <crc32>` of its body.
struct Bytes {
    exchanges: [Exchange; 16],
    resets: u32,
}

impl Bytes {
    const fn new() -> Self {
        Self {
            exchanges: [NONE; 16],
            resets: 0,
        }
    }

    fn of(&mut self, stream: u32) -> &mut Exchange {
        if let Some(at) = self.exchanges.iter().position(|e| e.stream == stream) {
            return &mut self.exchanges[at];
        }
        let at = self
            .exchanges
            .iter()
            .position(|e| e.stream == 0)
            .expect("too many exchanges at once");
        self.exchanges[at] = Exchange { stream, ..NONE };
        &mut self.exchanges[at]
    }
}

impl Service for Bytes {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        let exchange = self.of(stream);
        match name {
            b":method" => exchange.post = value == b"POST",
            b":path" => {
                let path = core::str::from_utf8(value).unwrap_or("");
                let mut parts = path.split('/');
                if let (Some(""), Some("bytes"), Some(length), Some(seed)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                {
                    exchange.length = length.parse().unwrap_or(0);
                    exchange.seed = seed.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }

    fn data(&mut self, stream: u32, data: &[u8]) {
        let exchange = self.of(stream);
        exchange.received += data.len();
        exchange.crc = crc32(exchange.crc, data);
    }

    fn respond(&mut self, stream: u32) -> Response {
        let exchange = self.of(stream);
        if exchange.post {
            let (received, crc) = (exchange.received, exchange.crc);
            let text = format_into(&mut exchange.answer, format_args!("{received} {crc:08x}"));
            exchange.answer_length = text.len();
            return Response {
                status: 200,
                content_type: "text/plain",
                length: exchange.answer_length,
            };
        }
        exchange.generator = Stream::new(exchange.seed);
        Response {
            status: 200,
            content_type: "application/octet-stream",
            length: exchange.length,
        }
    }

    fn body(&mut self, stream: u32, offset: usize, out: &mut [u8]) -> usize {
        let exchange = self.of(stream);
        if exchange.post {
            let end = exchange.answer_length.min(offset + out.len());
            out[..end - offset].copy_from_slice(&exchange.answer[offset..end]);
            if end == exchange.answer_length {
                exchange.stream = 0;
            }
            return end - offset;
        }
        // Pulled in order, so the stream goes on from where it was.
        assert_eq!(offset, exchange.generated, "a body pulled out of order");
        exchange.generator.fill(out);
        exchange.generated += out.len();
        if exchange.generated == exchange.length {
            exchange.stream = 0;
        }
        out.len()
    }

    fn reset(&mut self, stream: u32, _code: ErrorCode) {
        self.resets += 1;
        self.of(stream).stream = 0;
    }
}

hermes::thread!(H2C_SERVER, stack = 32768, priority = 15, h2c_server);
hermes::thread!(H2_SERVER, stack = 65536, priority = 15, h2_server);
static READY: Semaphore = Semaphore::new(0, 2);
static DONE: Semaphore = Semaphore::new(0, 2);

/// Serves h2c on 8080: curl's connection, then h2's.
fn h2c_server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8080), 1).unwrap();
    READY.give();
    // curl's GETs, curl's POST, and h2's.
    for _ in 0..3 {
        let (mut tcp, _) = listener.accept(Timeout::Forever).unwrap();
        let mut service = Bytes::new();
        let stats = http2::serve(&mut tcp, &mut service, LONG).unwrap();
        println!("http2: h2c served {:?}, {} resets", stats, service.resets);
        let _ = tcp.shutdown();
    }
    DONE.give();
}

/// Serves h2 over TLS on 8443, for curl, with ALPN saying h2.
fn h2_server() {
    let key = hermes_crypto::ed25519::SigningKey::from_seed(SERVER_ED25519_SEED);
    let chain = [SERVER_ED25519];
    let config = ServerConfig {
        certificate_chain: &chain,
        key: Some(ServerKey::Ed25519(&key)),
        cipher_suites: BOTH_VERSIONS,
        psks: &[],
        alpn: &[b"h2"],
    };
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8443), 1).unwrap();
    READY.give();
    for _ in 0..2 {
        let (tcp, _) = listener.accept(Timeout::Forever).unwrap();
        let mut tls = TlsStream::accept(tcp, config, LONG).unwrap();
        assert_eq!(tls.alpn(), Some(&b"h2"[..]));
        let mut service = Bytes::new();
        let stats = http2::serve(&mut tls, &mut service, LONG).unwrap();
        println!("http2: h2 over {:?} served {:?}", tls.version(), stats);
        let _ = tls.close(LONG);
    }
    DONE.give();
}

/// What the image's client heard of each response.
#[derive(Clone, Copy)]
struct Heard {
    stream: u32,
    status_ok: bool,
    length: usize,
    crc: u32,
    done: bool,
    reset: Option<ErrorCode>,
}

struct Collect {
    heard: [Heard; 8],
}

impl Collect {
    fn new() -> Self {
        Self {
            heard: [Heard {
                stream: 0,
                status_ok: false,
                length: 0,
                crc: 0,
                done: false,
                reset: None,
            }; 8],
        }
    }

    fn of(&mut self, stream: u32) -> &mut Heard {
        let at = match self.heard.iter().position(|h| h.stream == stream) {
            Some(at) => at,
            None => {
                let at = self.heard.iter().position(|h| h.stream == 0).unwrap();
                self.heard[at].stream = stream;
                at
            }
        };
        &mut self.heard[at]
    }
}

impl Responses for Collect {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        if name == b":status" {
            self.of(stream).status_ok = value == b"200";
        }
    }

    fn data(&mut self, stream: u32, data: &[u8]) {
        let heard = self.of(stream);
        heard.length += data.len();
        heard.crc = crc32(heard.crc, data);
    }

    fn done(&mut self, stream: u32) {
        self.of(stream).done = true;
    }

    fn reset(&mut self, stream: u32, code: ErrorCode) {
        self.of(stream).reset = Some(code);
    }
}

/// Several GETs at once and a POST of 100000 bytes, on one connection to one of h2's servers, each response
/// checked against the stream it should be.
fn exchange<S: hermes::net::stream::ByteStream>(stream: S) -> S
where
    S::Error: core::fmt::Debug,
{
    static mut POST: [u8; 100_000] = [0; 100_000];
    // SAFETY: the cases run one at a time, and this is the only user.
    let post = unsafe { &mut *(&raw mut POST) };
    Stream::new(77).fill(post);
    let mut client = Client::new(stream, LONG).unwrap();
    assert_eq!(client.server_streams(), 16);
    let wanted = [(40_000usize, 21u32), (3, 22), (70_000, 23), (0, 24)];
    let mut ids = [0u32; 5];
    for (at, (length, seed)) in wanted.iter().enumerate() {
        let mut path = [0; 32];
        let path = format_into(&mut path, format_args!("/bytes/{length}/{seed}"));
        ids[at] = client.request("GET", "peer.test", path, "https", &[]).unwrap();
    }
    ids[4] = client.request("POST", "peer.test", "/upload", "https", post).unwrap();
    let mut collect = Collect::new();
    client.finish(&mut collect, LONG).unwrap();
    client.ping(LONG).unwrap();
    for (at, (length, seed)) in wanted.iter().enumerate() {
        let heard = *collect.of(ids[at]);
        let mut expected = [0u8; 1024];
        let mut generator = Stream::new(*seed);
        let mut crc = 0;
        let mut left = *length;
        while left > 0 {
            let piece = left.min(expected.len());
            generator.fill(&mut expected[..piece]);
            crc = crc32(crc, &expected[..piece]);
            left -= piece;
        }
        assert!(
            heard.done && heard.status_ok && heard.reset.is_none(),
            "stream {}",
            ids[at]
        );
        assert_eq!((heard.length, heard.crc), (*length, crc), "stream {}", ids[at]);
    }
    let answer = *collect.of(ids[4]);
    assert!(answer.done && answer.status_ok);
    // "100000 xxxxxxxx" is 15 bytes.
    assert_eq!(answer.length, 15);
    client.close(LONG).unwrap()
}

hermes::ktest! {
    fn curl_and_h2_against_the_server_by_prior_knowledge() {
        let _ = interface();
        H2C_SERVER.start();
        H2_SERVER.start();
        READY.take(LONG).unwrap();
        READY.take(LONG).unwrap();
        let mut answer = [0; 1024];
        let line = ask("h2-curl 8080 h2c", &mut answer);
        println!("http2: curl h2c: {line}");
        assert_eq!(line, "ok");
        let line = ask("h2-client 8080", &mut answer);
        println!("http2: h2 client: {line}");
        assert_eq!(line, "ok");
    }

    fn curl_against_the_server_over_tls_with_alpn() {
        let mut answer = [0; 1024];
        let line = ask("h2-curl 8443 tls", &mut answer);
        println!("http2: curl over TLS: {line}");
        assert_eq!(line, "ok");
        DONE.take(LONG).unwrap();
        DONE.take(LONG).unwrap();
    }

    fn the_client_of_h2_by_prior_knowledge() {
        let mut answer = [0; 512];
        let line = ask("h2-ports", &mut answer);
        let port: u16 = line.split(' ').find_map(|pair| pair.strip_prefix("h2c=")).unwrap().parse().unwrap();
        let tcp = TcpStream::connect(SocketAddr::new(HOST, port), LONG).unwrap();
        let mut tcp = exchange(tcp);
        let _ = tcp.shutdown();
        drop(tcp);
        // The peer's view: five streams, more than one at once, and this end's SETTINGS acknowledged.
        let mut line = "none";
        for _ in 0..100 {
            line = ask("h2-last h2c", &mut answer);
            if line != "none" {
                break;
            }
            hermes::time::sleep(50);
        }
        println!("http2: h2's server saw {line}");
        assert!(line.starts_with("streams=5 ") && line.ends_with(" acked=1") && !line.contains("most=1 "), "{line}");
    }

    fn the_client_of_h2_over_tls_with_alpn() {
        let mut answer = [0; 512];
        let line = ask("h2-ports", &mut answer);
        let port: u16 = line.split(' ').find_map(|pair| pair.strip_prefix("h2=")).unwrap().parse().unwrap();
        let mut config = ClientConfig::new("peer.test", ANCHORS);
        config.alpn = &[b"h2", b"http/1.1"];
        let tls = TlsStream::connect(SocketAddr::new(HOST, port), config, LONG).unwrap();
        assert_eq!(tls.alpn(), Some(&b"h2"[..]));
        let tls = exchange(tls);
        tls.close(LONG).unwrap();
    }
}

hermes::ktest_main!("net_http2");
