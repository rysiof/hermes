//! TLS 1.2 and DTLS 1.2 against the host's OpenSSL, `openssl s_server` and `s_client` on loopback: a
//! stranger at each end of each, before an image does the same through QEMU. What OpenSSL says it agreed
//! on is read from what it prints, so each end's view is checked by the other's.

use hermes_crypto::tls::{
    Alert, BOTH_VERSIONS, Buffers, CipherSuite, ClientConfig, Connection, DEFAULT_SUITES, MAX_RECORD, PSK_SUITES, Psk,
    ServerConfig, ServerKey, TLS12_SUITES, TlsError, Version,
};
use hermes_crypto::{ed25519, p256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CERTS: &str = "tools/net_peer/certs";

fn cert(name: &str) -> String {
    format!("{CERTS}/{name}")
}

fn der(name: &str) -> &'static [u8] {
    Box::leak(std::fs::read(cert(name)).unwrap().into_boxed_slice())
}

fn anchors() -> &'static [&'static [u8]] {
    Box::leak(Box::new([der("ca-ed25519.der"), der("ca-p256.der")]))
}

const PSK_KEY: [u8; 16] = [0x11; 16];
const PSK: Psk<'static> = Psk {
    identity: b"hermes",
    key: &PSK_KEY,
};

fn psk_hex() -> String {
    PSK_KEY.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random() -> [u8; 64] {
    let mut out = [0; 64];
    let mut file = std::fs::File::open("/dev/urandom").unwrap();
    file.read_exact(&mut out).unwrap();
    out
}

fn buffers() -> Buffers<Vec<u8>> {
    Buffers {
        rx: vec![0; MAX_RECORD],
        tx: vec![0; 3 * MAX_RECORD],
        hs: vec![0; 8192],
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// OpenSSL running, with what it prints, both streams, gathered as it goes.
struct OpenSsl {
    child: Child,
    output: Arc<Mutex<String>>,
}

impl OpenSsl {
    fn start(args: &[&str]) -> Self {
        let mut child = Command::new("openssl")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("openssl on the host");
        let output = Arc::new(Mutex::new(String::new()));
        for stream in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let output = output.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0; 4096];
                while let Ok(count) = stream.read(&mut buffer) {
                    if count == 0 {
                        break;
                    }
                    output
                        .lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&buffer[..count]));
                }
            });
        }
        Self { child, output }
    }

    fn output(&self) -> String {
        self.output.lock().unwrap().clone()
    }

    fn type_in(&mut self, text: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    /// Waits for it to say `what`, or panics with all it said.
    fn wait_for(&self, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.output().contains(what) {
            assert!(
                Instant::now() < deadline,
                "OpenSSL never said {what:?}:\n{}",
                self.output()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(mut self) -> String {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = self.child.kill();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.wait();
        std::thread::sleep(Duration::from_millis(50));
        self.output()
    }
}

impl Drop for OpenSsl {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn connect(port: u16) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                return stream;
            }
            Err(error) if Instant::now() > deadline => panic!("nothing on {port}: {error}"),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

type Tls<'a> = Connection<'a, Vec<u8>>;

fn flush(tls: &mut Tls<'_>, tcp: &mut TcpStream) {
    while !tls.outgoing().is_empty() {
        let count = tcp.write(tls.outgoing()).unwrap();
        tls.sent(count);
    }
}

/// Reads what TCP has and gives it to TLS: false at the end of the stream.
fn fill(tls: &mut Tls<'_>, tcp: &mut TcpStream) -> Result<bool, TlsError> {
    let room = tls.incoming();
    assert!(!room.is_empty());
    let count = tcp.read(room).unwrap_or(0);
    if count == 0 {
        return Ok(false);
    }
    let result = tls.received(count);
    flush(tls, tcp);
    result.map(|()| true)
}

fn handshake(tls: &mut Tls<'_>, tcp: &mut TcpStream) -> Result<(), TlsError> {
    while tls.is_handshaking() {
        flush(tls, tcp);
        if !fill(tls, tcp)? {
            return Err(tls.error().unwrap_or(TlsError::Closed));
        }
    }
    flush(tls, tcp);
    tls.error().map_or(Ok(()), Err)
}

/// Everything that comes until the peer closes.
fn read_to_end(tls: &mut Tls<'_>, tcp: &mut TcpStream) -> Vec<u8> {
    let mut all = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = tls.read(&mut buffer).unwrap();
        all.extend_from_slice(&buffer[..count]);
        if count == 0 && (tls.is_peer_closed() || !fill(tls, tcp).unwrap()) {
            return all;
        }
    }
}

/// `openssl s_server -www` with `args`, and this client asking it for its page: what it agreed on, by
/// this end's account, and the page, which is OpenSSL's.
fn get_page(server_args: &[&str], config: ClientConfig<'_>) -> Result<(Version, CipherSuite, String), TlsError> {
    let port = free_port();
    let accept = format!("127.0.0.1:{port}");
    let mut args = vec!["s_server", "-accept", &accept, "-www", "-naccept", "1"];
    args.extend_from_slice(server_args);
    let server = OpenSsl::start(&args);
    let mut tcp = connect(port);
    let mut tls = Tls::client(config, random(), buffers()).unwrap();
    let result = handshake(&mut tls, &mut tcp);
    if let Err(error) = result {
        drop(tcp);
        eprintln!("{}", server.finish());
        return Err(error);
    }
    tls.write(b"GET / HTTP/1.0\r\n\r\n").unwrap();
    flush(&mut tls, &mut tcp);
    let page = String::from_utf8_lossy(&read_to_end(&mut tls, &mut tcp)).into_owned();
    tls.close();
    flush(&mut tls, &mut tcp);
    drop(server);
    Ok((tls.version().unwrap(), tls.suite().unwrap(), page))
}

fn client(suites: &'static [CipherSuite]) -> ClientConfig<'static> {
    let mut config = ClientConfig::new("peer.test", anchors());
    config.cipher_suites = suites;
    config
}

const ED25519: [&str; 4] = [
    "-cert",
    "tools/net_peer/certs/server-ed25519.pem",
    "-key",
    "tools/net_peer/certs/server-ed25519.key",
];
const P256: [&str; 6] = [
    "-cert",
    "tools/net_peer/certs/server-p256.pem",
    "-cert_chain",
    "tools/net_peer/certs/inter-p256.pem",
    "-key",
    "tools/net_peer/certs/server-p256.key",
];

/// OpenSSL's name for each of TLS 1.2's suites here.
fn openssl_name(suite: CipherSuite) -> &'static str {
    match suite {
        CipherSuite::EcdheEcdsaAes128GcmSha256 => "ECDHE-ECDSA-AES128-GCM-SHA256",
        CipherSuite::EcdheEcdsaAes256GcmSha384 => "ECDHE-ECDSA-AES256-GCM-SHA384",
        CipherSuite::EcdheEcdsaChaCha20Poly1305Sha256 => "ECDHE-ECDSA-CHACHA20-POLY1305",
        CipherSuite::EcdheEcdsaAes128Ccm8 => "ECDHE-ECDSA-AES128-CCM8",
        CipherSuite::PskAes128GcmSha256 => "PSK-AES128-GCM-SHA256",
        CipherSuite::PskAes128Ccm8 => "PSK-AES128-CCM8",
        _ => unreachable!("TLS 1.3's"),
    }
}

#[test]
fn a_client_of_each_suite_against_s_server() {
    for (key, group) in [(&ED25519[..], "X25519"), (&P256[..], "P-256")] {
        for suite in TLS12_SUITES {
            // CCM-8's 64-bit tag is below OpenSSL's default security level.
            let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
            let mut args = vec!["-tls1_2", "-cipher", &cipher, "-groups", group];
            args.extend_from_slice(key);
            let (version, agreed, page) =
                get_page(&args, client(core::slice::from_ref(suite))).unwrap_or_else(|e| panic!("{suite:?}: {e:?}"));
            assert_eq!((version, agreed), (Version::Tls12, *suite));
            assert!(
                page.contains(&format!("New, TLSv1.2, Cipher is {}", openssl_name(*suite))),
                "{page}"
            );
            assert!(page.contains("Extended master secret: yes"), "{page}");
        }
    }
}

#[test]
fn a_client_with_psks_against_s_server() {
    let key = psk_hex();
    for suite in PSK_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = [
            "-tls1_2",
            "-nocert",
            "-psk",
            &key,
            "-psk_identity",
            "hermes",
            "-cipher",
            &cipher,
        ];
        let mut config = client(core::slice::from_ref(suite));
        config.psk = Some(PSK);
        let (version, agreed, page) = get_page(&args, config).unwrap();
        assert_eq!((version, agreed), (Version::Tls12, *suite));
        assert!(page.contains(&format!("Cipher is {}", openssl_name(*suite))), "{page}");
    }
    // The wrong key: OpenSSL can't open the client's Finished.
    let args = [
        "-tls1_2",
        "-nocert",
        "-psk",
        "22222222222222222222222222222222",
        "-psk_identity",
        "hermes",
    ];
    let mut config = client(PSK_SUITES);
    config.psk = Some(PSK);
    let cipher = "PSK-AES128-GCM-SHA256";
    let args = [&args[..], &["-cipher", cipher]].concat();
    assert_eq!(
        get_page(&args, config).err(),
        Some(TlsError::Received(Alert::BadRecordMac))
    );
}

#[test]
fn versions_against_s_server() {
    // Offering both: OpenSSL's default is 1.3, and with 1.2 at most it's 1.2.
    let (version, _, page) = get_page(&ED25519, client(BOTH_VERSIONS)).unwrap();
    assert_eq!(version, Version::Tls13);
    assert!(page.contains("TLSv1.3"), "{page}");
    let args = [&["-tls1_2"][..], &ED25519].concat();
    let (version, _, _) = get_page(&args, client(BOTH_VERSIONS)).unwrap();
    assert_eq!(version, Version::Tls12);
    // OpenSSL does 1.3, so its random says it's been asked for 1.2 alone, which this client did.
    let (version, _, _) = get_page(&ED25519, client(TLS12_SUITES)).unwrap();
    assert_eq!(version, Version::Tls12);
    // No extended master secret, and this client refuses.
    let args = [&["-tls1_2", "-no_ems"][..], &ED25519].concat();
    assert_eq!(
        get_page(&args, client(TLS12_SUITES)).err(),
        Some(TlsError::Sent(Alert::HandshakeFailure))
    );
    // Asked for a certificate, the client says it has none, and OpenSSL, not insisting, carries on.
    let args = [&["-tls1_2", "-verify", "1"][..], &ED25519].concat();
    let (version, _, _) = get_page(&args, client(TLS12_SUITES)).unwrap();
    assert_eq!(version, Version::Tls12);
}

/// s_server, not -www, with a HelloRequest typed in: the client says no, by a warning, without a second
/// handshake. OpenSSL, as a server, takes that warning as the end.
#[test]
fn a_hello_request_from_s_server_is_refused() {
    let port = free_port();
    let accept = format!("127.0.0.1:{port}");
    let mut args = vec!["s_server", "-accept", &accept, "-naccept", "1", "-tls1_2"];
    args.extend_from_slice(&ED25519);
    let mut server = OpenSsl::start(&args);
    let mut tcp = connect(port);
    let mut tls = Tls::client(client(TLS12_SUITES), random(), buffers()).unwrap();
    handshake(&mut tls, &mut tcp).unwrap();
    server.wait_for("CIPHER is");
    // s_server doesn't flush what it says about this, so there's nothing to wait for but the HelloRequest.
    server.type_in("R\n");
    let mut buffer = [0; 64];
    // The HelloRequest comes, and the warning goes back, with nothing else: no ClientHello.
    fill(&mut tls, &mut tcp).unwrap();
    assert_eq!(tls.read(&mut buffer), Ok(0));
    assert!(tls.is_connected(), "{:?}", tls.error());
    server.wait_for("no renegotiation");
    while fill(&mut tls, &mut tcp).unwrap_or(false) {}
    let said = server.finish();
    assert!(said.contains("0 client renegotiates"), "{said}");
}

/// This server, and `openssl s_client` connecting in with `args`, saying `line` and having it echoed: what
/// s_client printed.
fn s_client_to(config: ServerConfig<'_>, args: &[&str], line: &str) -> (Option<TlsError>, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connect = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let mut all = vec!["s_client", "-connect", &connect, "-servername", "peer.test", "-ign_eof"];
    all.extend_from_slice(args);
    let mut client = OpenSsl::start(&all);
    let (mut tcp, _) = listener.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut tls = Tls::server(config, random(), buffers());
    if let Err(error) = handshake(&mut tls, &mut tcp) {
        drop(tcp);
        return (Some(error), client.finish());
    }
    client.type_in(line);
    let mut got = Vec::new();
    let mut buffer = [0; 256];
    while !got.ends_with(b"\n") {
        let count = tls.read(&mut buffer).unwrap();
        got.extend_from_slice(&buffer[..count]);
        if count == 0 && !fill(&mut tls, &mut tcp).unwrap() {
            break;
        }
    }
    tls.write(&got).unwrap();
    tls.close();
    flush(&mut tls, &mut tcp);
    client.wait_for(line.trim());
    drop(tcp);
    (tls.error(), client.finish())
}

fn server_config<'a>(key: ServerKey<'a>, suites: &'a [CipherSuite]) -> ServerConfig<'a> {
    let chain: &'static [&'static [u8]] = match key {
        ServerKey::Ed25519(_) => Box::leak(Box::new([der("server-ed25519.der")])),
        ServerKey::P256(_) => Box::leak(Box::new([der("server-p256.der"), der("inter-p256.der")])),
    };
    ServerConfig {
        certificate_chain: chain,
        key: Some(key),
        cipher_suites: suites,
        psks: &[PSK],
        alpn: &[],
    }
}

#[test]
fn s_client_against_a_server_of_each_suite() {
    let ed = ed25519::SigningKey::from_seed(der("server-ed25519.seed").try_into().unwrap());
    let p256 = p256::SigningKey::from_secret(der("server-p256.scalar").try_into().unwrap()).unwrap();
    for (key, ca, group) in [
        (ServerKey::Ed25519(&ed), "ca-ed25519.pem", "X25519"),
        (ServerKey::P256(&p256), "ca-p256.pem", "P-256"),
    ] {
        for suite in TLS12_SUITES {
            let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
            let ca = cert(ca);
            let args = [
                "-tls1_2",
                "-cipher",
                &cipher,
                "-groups",
                group,
                "-CAfile",
                &ca,
                "-verify_hostname",
                "peer.test",
                "-verify_return_error",
            ];
            let (error, said) = s_client_to(server_config(key, TLS12_SUITES), &args, "hello\n");
            assert_eq!(error, None, "{said}");
            assert!(said.contains(&format!("Cipher is {}", openssl_name(*suite))), "{said}");
            assert!(said.contains("Verify return code: 0 (ok)"), "{said}");
            assert!(said.contains("Extended master secret: yes"), "{said}");
            assert!(
                said.contains(&format!(
                    "Peer Temp Key: {}",
                    group.replace("P-256", "ECDH, prime256v1")
                )),
                "{said}"
            );
        }
    }
    // PSKs.
    let key = psk_hex();
    for suite in PSK_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = ["-tls1_2", "-psk", &key, "-psk_identity", "hermes", "-cipher", &cipher];
        let (error, said) = s_client_to(server_config(ServerKey::Ed25519(&ed), PSK_SUITES), &args, "psk\n");
        assert_eq!(error, None, "{said}");
        assert!(said.contains(&format!("Cipher is {}", openssl_name(*suite))), "{said}");
    }
    // s_client of 1.3 and 1.2 against a server of both gets 1.3; of 1.2 alone, 1.2.
    let ca = cert("ca-ed25519.pem");
    let (error, said) = s_client_to(
        server_config(ServerKey::Ed25519(&ed), BOTH_VERSIONS),
        &["-CAfile", &ca],
        "v\n",
    );
    assert_eq!(error, None, "{said}");
    assert!(said.contains("New, TLSv1.3"), "{said}");
    let (error, said) = s_client_to(
        server_config(ServerKey::Ed25519(&ed), BOTH_VERSIONS),
        &["-CAfile", &ca, "-tls1_2"],
        "v\n",
    );
    assert_eq!(error, None, "{said}");
    assert!(said.contains("New, TLSv1.2"), "{said}");
    // Without the extended master secret, refused.
    let (error, _) = s_client_to(
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        &["-tls1_2", "-no_ems"],
        "v\n",
    );
    assert_eq!(error, Some(TlsError::Sent(Alert::HandshakeFailure)));
}

/// ALPN (RFC 7301) both ways, in both versions: s_client offering h2 and http/1.1 to a server of h2, and
/// this client offering them to s_server, which speaks only h2. DESIGN.md §7.79.
#[test]
fn alpn_against_s_client_and_s_server() {
    let ed = ed25519::SigningKey::from_seed(der("server-ed25519.seed").try_into().unwrap());
    let ca = cert("ca-ed25519.pem");
    for version in ["-tls1_3", "-tls1_2"] {
        let mut config = server_config(ServerKey::Ed25519(&ed), BOTH_VERSIONS);
        config.alpn = &[b"h2"];
        let (error, said) = s_client_to(config, &["-CAfile", &ca, version, "-alpn", "http/1.1,h2"], "a\n");
        assert_eq!(error, None, "{said}");
        assert!(said.contains("ALPN protocol: h2"), "{said}");
        // Offering only what this server doesn't speak.
        let mut config = server_config(ServerKey::Ed25519(&ed), BOTH_VERSIONS);
        config.alpn = &[b"h2"];
        let (error, said) = s_client_to(config, &["-CAfile", &ca, version, "-alpn", "http/1.1"], "a\n");
        assert_eq!(error, Some(TlsError::Sent(Alert::NoApplicationProtocol)), "{said}");
        assert!(said.contains("no application protocol"), "{said}");
    }
    for (version, suites) in [("-tls1_3", DEFAULT_SUITES), ("-tls1_2", TLS12_SUITES)] {
        let port = free_port();
        let accept = format!("127.0.0.1:{port}");
        let mut args = vec!["s_server", "-accept", &accept, "-naccept", "1", "-alpn", "h2", version];
        args.extend_from_slice(&ED25519);
        let server = OpenSsl::start(&args);
        let mut tcp = connect(port);
        let mut config = client(suites);
        config.alpn = &[b"http/1.1", b"h2"];
        let mut tls = Tls::client(config, random(), buffers()).unwrap();
        let result = handshake(&mut tls, &mut tcp);
        drop(tcp);
        let said = server.finish();
        assert_eq!(result, Ok(()), "{said}");
        assert_eq!(tls.alpn(), Some(&b"h2"[..]), "{said}");
    }
}

/// s_client's `R` renegotiates: this server says no, and never does a second handshake.
#[test]
fn renegotiation_from_s_client_is_refused() {
    let ed = ed25519::SigningKey::from_seed(der("server-ed25519.seed").try_into().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let connect = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    // Not -ign_eof, which turns s_client's command letters off.
    let mut client = OpenSsl::start(&["s_client", "-connect", &connect, "-tls1_2"]);
    let (mut tcp, _) = listener.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut tls = Tls::server(
        server_config(ServerKey::Ed25519(&ed), TLS12_SUITES),
        random(),
        buffers(),
    );
    handshake(&mut tls, &mut tcp).unwrap();
    client.wait_for("Extended master secret");
    client.type_in("R\n");
    client.wait_for("RENEGOTIATING");
    // The ClientHello comes, sealed, and the warning goes back.
    let _ = fill(&mut tls, &mut tcp);
    assert!(tls.is_connected(), "{:?}", tls.error());
    assert_eq!(tls.readable(), 0);
    drop(tcp);
    let said = client.finish();
    assert!(said.contains("no renegotiation"), "{said}");
}

// DTLS 1.2.

type Dtls<'a> = hermes_crypto::tls::dtls::Dtls<'a, Vec<u8>>;
use hermes_crypto::tls::dtls::{DtlsBuffers, DtlsConfig, Hello, check_hello};
use std::net::UdpSocket;

fn dtls_buffers() -> DtlsBuffers<Vec<u8>> {
    DtlsBuffers {
        hs: vec![0; 8192],
        flight: vec![0; 8192],
        tx: vec![0; 32768],
        app: vec![0; 8192],
    }
}

fn millis(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

/// Sends what's waiting, and takes a datagram if one comes before the deadline, passing it through
/// `lose`, which says whether it's lost: false when the deadline passed instead.
fn dtls_step(
    dtls: &mut Dtls<'_>,
    socket: &UdpSocket,
    start: Instant,
    lose: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<bool, TlsError> {
    let mut out = [0u8; 4096];
    while let Some(length) = dtls.next_datagram(&mut out) {
        socket.send(&out[..length]).unwrap();
    }
    let wait = dtls
        .deadline()
        .map_or(2000, |deadline| deadline.saturating_sub(millis(start)).max(1));
    socket.set_read_timeout(Some(Duration::from_millis(wait))).unwrap();
    match socket.recv(&mut out) {
        Ok(length) => {
            if !lose(&out[..length]) {
                dtls.receive(&mut out[..length], millis(start))?;
            }
            Ok(true)
        }
        Err(_) => {
            dtls.on_timeout(millis(start))?;
            Ok(false)
        }
    }
}

const DTLS_SERVER_ARGS: [&str; 6] = [
    "-cert",
    "tools/net_peer/certs/server-p256.pem",
    "-cert_chain",
    "tools/net_peer/certs/inter-p256.pem",
    "-key",
    "tools/net_peer/certs/server-p256.key",
];

/// This client against `openssl s_server -dtls1_2` with `args`, losing what `lose` says of what comes:
/// connects, says a line OpenSSL has to print, and reads one typed back. What OpenSSL printed, and how
/// many timeouts it took.
fn dtls_client_against(
    args: &[&str],
    config: ClientConfig<'_>,
    dtls: DtlsConfig,
    lose: &mut dyn FnMut(&[u8]) -> bool,
) -> (Result<CipherSuite, TlsError>, String, usize) {
    let port = free_port();
    let accept = format!("127.0.0.1:{port}");
    let mut all = vec!["s_server", "-dtls1_2", "-accept", &accept, "-naccept", "1", "-timeout"];
    all.extend_from_slice(args);
    let mut server = OpenSsl::start(&all);
    server.wait_for("ACCEPT");
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.connect(("127.0.0.1", port)).unwrap();
    let start = Instant::now();
    let mut dtls = Dtls::client(config, dtls, random(), dtls_buffers(), 0).unwrap();
    let mut timeouts = 0;
    while dtls.is_handshaking() {
        match dtls_step(&mut dtls, &socket, start, lose) {
            Ok(true) => {}
            Ok(false) => timeouts += 1,
            Err(error) => return (Err(error), server.finish(), timeouts),
        }
    }
    dtls.write(b"from hermes\n").unwrap();
    let _ = dtls_step(&mut dtls, &socket, start, &mut |_| false);
    server.wait_for("from hermes");
    server.type_in("from openssl\n");
    let mut got = [0; 64];
    let mut read = None;
    for _ in 0..50 {
        if let Some(length) = dtls.read(&mut got).unwrap() {
            read = Some(length);
            break;
        }
        dtls_step(&mut dtls, &socket, start, &mut |_| false).unwrap();
    }
    assert_eq!(read.map(|length| &got[..length]), Some(&b"from openssl\n"[..]));
    let suite = dtls.suite().unwrap();
    dtls.close();
    let _ = dtls_step(&mut dtls, &socket, start, &mut |_| true);
    (Ok(suite), server.finish(), timeouts)
}

#[test]
fn a_dtls_client_of_each_suite_against_s_server() {
    for suite in TLS12_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = [&["-cipher", &cipher][..], &DTLS_SERVER_ARGS].concat();
        let (agreed, said, timeouts) = dtls_client_against(
            &args,
            client(core::slice::from_ref(suite)),
            DtlsConfig::DEFAULT,
            &mut |_| false,
        );
        assert_eq!(agreed, Ok(*suite), "{said}");
        assert!(said.contains(&format!("CIPHER is {}", openssl_name(*suite))), "{said}");
        assert_eq!(timeouts, 0);
    }
    let key = psk_hex();
    for suite in PSK_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = ["-nocert", "-psk", &key, "-psk_identity", "hermes", "-cipher", &cipher];
        let mut config = client(core::slice::from_ref(suite));
        config.psk = Some(PSK);
        let (agreed, said, _) = dtls_client_against(&args, config, DtlsConfig::DEFAULT, &mut |_| false);
        assert_eq!(agreed, Ok(*suite), "{said}");
    }
}

/// OpenSSL sends in datagrams of 300 bytes, so its chain comes in fragments; and its first flight's
/// datagrams are each lost once, so this client's timer sends its hello again until they've all come.
#[test]
fn a_dtls_client_with_fragments_and_loss_against_s_server() {
    let args = [&["-mtu", "300"][..], &DTLS_SERVER_ARGS].concat();
    let dtls = DtlsConfig {
        handshake_timeout_min_ms: 200,
        max_datagram: 300,
        ..DtlsConfig::DEFAULT
    };
    let mut seen: Vec<Vec<u8>> = Vec::new();
    let mut lost = 0;
    let (agreed, said, timeouts) = dtls_client_against(&args, client(TLS12_SUITES), dtls, &mut |datagram| {
        // The first of each datagram of the server's hello flight, after its HelloVerifyRequest.
        let first = datagram[0] == 22 && datagram[13] != 3 && !seen.iter().any(|old| old[13..] == datagram[13..]);
        if first && lost < 3 {
            seen.push(datagram.to_vec());
            lost += 1;
            return true;
        }
        false
    });
    assert!(agreed.is_ok(), "{agreed:?}: {said}");
    assert!(lost >= 1 && timeouts >= 1, "{lost} lost, {timeouts} timeouts");
}

/// This server, with the stateless cookie, and `openssl s_client -dtls1_2` with `args`.
fn s_client_to_dtls(config: ServerConfig<'_>, args: &[&str]) -> (Result<CipherSuite, TlsError>, String) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let connect = format!("127.0.0.1:{}", socket.local_addr().unwrap().port());
    let mut all = vec![
        "s_client",
        "-dtls1_2",
        "-connect",
        &connect,
        "-servername",
        "peer.test",
        "-timeout",
        "-ign_eof",
    ];
    all.extend_from_slice(args);
    let mut client = OpenSsl::start(&all);
    let secret: [u8; 32] = random()[..32].try_into().unwrap();
    let start = Instant::now();
    let mut buffer = [0u8; 4096];
    socket.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let (mut dtls, mut first, peer) = loop {
        let (length, peer) = socket.recv_from(&mut buffer).unwrap();
        let mut answer = [0u8; 256];
        match check_hello(&secret, peer.to_string().as_bytes(), &buffer[..length], &mut answer) {
            Hello::Answer(answer_length) => {
                socket.send_to(&answer[..answer_length], peer).unwrap();
            }
            verified @ Hello::Verified { .. } => {
                let dtls = Dtls::server(config, DtlsConfig::DEFAULT, random(), dtls_buffers(), verified).unwrap();
                break (dtls, buffer[..length].to_vec(), peer);
            }
            Hello::Ignore => {}
        }
    };
    socket.connect(peer).unwrap();
    if let Err(error) = dtls.receive(&mut first, 0) {
        return (Err(error), client.finish());
    }
    while dtls.is_handshaking() {
        if let Err(error) = dtls_step(&mut dtls, &socket, start, &mut |_| false) {
            let _ = dtls_step(&mut dtls, &socket, start, &mut |_| true);
            return (Err(error), client.finish());
        }
    }
    let _ = dtls_step(&mut dtls, &socket, start, &mut |_| false);
    client.type_in("echo me\n");
    let mut got = [0; 64];
    let mut echoed = false;
    for _ in 0..50 {
        if let Some(length) = dtls.read(&mut got).unwrap() {
            dtls.write(&got[..length]).unwrap();
            echoed = true;
            break;
        }
        dtls_step(&mut dtls, &socket, start, &mut |_| false).unwrap();
    }
    assert!(echoed, "{}", client.output());
    let _ = dtls_step(&mut dtls, &socket, start, &mut |_| true);
    // s_client prints what comes, and not what it sends.
    client.wait_for("echo me");
    // close_notify, on which s_client ends.
    let suite = dtls.suite().unwrap();
    dtls.close();
    let mut out = [0u8; 256];
    while let Some(length) = dtls.next_datagram(&mut out) {
        socket.send(&out[..length]).unwrap();
    }
    (Ok(suite), client.finish())
}

#[test]
fn s_client_against_a_dtls_server_of_each_suite() {
    let p256 = p256::SigningKey::from_secret(der("server-p256.scalar").try_into().unwrap()).unwrap();
    let ca = cert("ca-p256.pem");
    for suite in TLS12_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = [
            "-cipher",
            &cipher,
            "-CAfile",
            &ca,
            "-verify_hostname",
            "peer.test",
            "-verify_return_error",
        ];
        let (agreed, said) = s_client_to_dtls(server_config(ServerKey::P256(&p256), TLS12_SUITES), &args);
        assert_eq!(agreed, Ok(*suite), "{said}");
        assert!(said.contains(&format!("Cipher is {}", openssl_name(*suite))), "{said}");
        assert!(said.contains("Verify return code: 0 (ok)"), "{said}");
        assert!(said.contains("Extended master secret: yes"), "{said}");
    }
    let key = psk_hex();
    for suite in PSK_SUITES {
        let cipher = format!("{}@SECLEVEL=0", openssl_name(*suite));
        let args = ["-psk", &key, "-psk_identity", "hermes", "-cipher", &cipher];
        let (agreed, said) = s_client_to_dtls(server_config(ServerKey::P256(&p256), PSK_SUITES), &args);
        assert_eq!(agreed, Ok(*suite), "{said}");
    }
}
