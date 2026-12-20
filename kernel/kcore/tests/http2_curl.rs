//! kcore's HTTP/2 server against the host's curl (libcurl's nghttp2) on loopback: by prior knowledge, several
//! paths at once on one connection, and a POST bigger than every window. Before the kernel's test does the same
//! through QEMU. DESIGN.md §7.79.

use hermes_kcore::net::http2::{Buffers, Connection, ErrorCode, Handler, StreamState};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::time::Duration;

type Conn = Connection<Vec<u8>, 8>;

#[derive(Default)]
struct Requests {
    paths: HashMap<u32, String>,
    bodies: HashMap<u32, Vec<u8>>,
    ready: Vec<u32>,
}

impl Handler for Requests {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        if name == b":path" {
            self.paths.insert(stream, String::from_utf8_lossy(value).into_owned());
        }
    }
    fn headers(&mut self, stream: u32, end_stream: bool) {
        if end_stream {
            self.ready.push(stream);
        }
    }
    fn data(&mut self, stream: u32, data: &[u8], end_stream: bool) {
        self.bodies.entry(stream).or_default().extend_from_slice(data);
        if end_stream {
            self.ready.push(stream);
        }
    }
    fn reset(&mut self, stream: u32, _code: ErrorCode) {
        self.ready.retain(|id| *id != stream);
    }
}

fn body_for(path: &str, posted: Option<&Vec<u8>>) -> Vec<u8> {
    if let Some(posted) = posted {
        return format!("{}", posted.len()).into_bytes();
    }
    let length: usize = path.trim_start_matches("/bytes/").parse().unwrap_or(0);
    (0..length).map(|i| (i * 7 % 251) as u8).collect()
}

/// One connection, served until curl closes it.
fn serve(mut tcp: TcpStream) {
    tcp.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let mut conn = Conn::server(Buffers {
        tx: vec![0; 30_000],
        block: vec![0; 4096],
        field: vec![0; 1024],
    });
    let mut requests = Requests::default();
    let mut rx = vec![0u8; 20_000];
    let mut rx_length = 0;
    let mut outgoing: Vec<(u32, Vec<u8>, usize)> = Vec::new();
    loop {
        let out = conn.outgoing().to_vec();
        tcp.write_all(&out).unwrap();
        conn.sent(out.len());
        for id in std::mem::take(&mut requests.ready) {
            let body = body_for(&requests.paths[&id], requests.bodies.get(&id));
            let length = body.len().to_string();
            conn.send_headers(
                id,
                &[(b":status", b"200"), (b"content-length", length.as_bytes())],
                body.is_empty(),
            )
            .unwrap();
            outgoing.push((id, body, 0));
        }
        for (id, body, sent) in outgoing.iter_mut() {
            while *sent < body.len() {
                let count = conn.send_data(*id, &body[*sent..], true).unwrap();
                let out = conn.outgoing().to_vec();
                tcp.write_all(&out).unwrap();
                conn.sent(out.len());
                if count == 0 {
                    break;
                }
                *sent += count;
            }
        }
        outgoing.retain(|(id, body, sent)| *sent < body.len() && conn.stream_state(*id) != StreamState::Closed);
        match tcp.read(&mut rx[rx_length..]) {
            Ok(0) => return,
            Ok(count) => rx_length += count,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(error) => panic!("{error}"),
        }
        let taken = conn.receive(&rx[..rx_length], &mut requests).unwrap();
        rx.copy_within(taken..rx_length, 0);
        rx_length -= taken;
    }
}

#[test]
fn curl_by_prior_knowledge() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (tcp, _) = listener.accept().unwrap();
            serve(tcp);
        }
    });
    let directory = std::env::temp_dir().join(format!("h2curl{port}"));
    std::fs::create_dir_all(&directory).unwrap();
    let lengths = [70_000usize, 1, 20_000, 100_000];
    let mut args: Vec<String> = [
        "-sS",
        "--http2-prior-knowledge",
        "--parallel",
        "-w",
        "%{http_version} %{num_connects}\\n",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for (at, length) in lengths.iter().enumerate() {
        args.push("-o".into());
        args.push(directory.join(at.to_string()).display().to_string());
        args.push(format!("http://127.0.0.1:{port}/bytes/{length}"));
    }
    let output = Command::new("curl").args(&args).output().expect("curl on the host");
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let connections: u32 = said
        .split_whitespace()
        .skip(1)
        .step_by(2)
        .map(|n| n.parse::<u32>().unwrap())
        .sum();
    assert!(
        said.split_whitespace().step_by(2).all(|version| version == "2"),
        "{said}"
    );
    assert_eq!(connections, 1, "{said}");
    for (at, length) in lengths.iter().enumerate() {
        let got = std::fs::read(directory.join(at.to_string())).unwrap();
        assert_eq!(got, body_for(&format!("/bytes/{length}"), None), "{length}");
    }
    let posted = directory.join("post");
    std::fs::write(&posted, vec![5u8; 200_000]).unwrap();
    let output = Command::new("curl")
        .args(["-sS", "--http2-prior-knowledge", "--data-binary"])
        .arg(format!("@{}", posted.display()))
        .arg(format!("http://127.0.0.1:{port}/upload"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "200000",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
}
