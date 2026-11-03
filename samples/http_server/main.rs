//! A tiny HTTP server and its client, in one image over loopback:
//!
//! A server thread answers on port 8080 with a page at `/`, its status as JSON at `/status`, a
//! switch to turn on and off with a POST to `/led`, and a 404 for anything else. The main thread
//! asks it for each of these with `hermes::net::http` and prints what came back.
//!
//!     bazel run //samples/http_server:http_server_qemu_riscv64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::json;
use hermes::net::http::{self, Answer, Request};
use hermes::net::socket::TcpListener;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const PORT: u16 = 8080;
const WAIT: Timeout = Timeout::from_millis(30_000);
const PAGE: &str = "<html><body><h1>Hello from Hermes</h1><p>See /status.</p></body></html>";

/// What the client asks for, in order, and so how many requests the server answers.
const REQUESTS: [(&str, &str, &str); 5] = [
    ("GET", "/", ""),
    ("GET", "/status", ""),
    ("POST", "/led", "on"),
    ("GET", "/status", ""),
    ("GET", "/nothing-here", ""),
];

static READY: Semaphore = Semaphore::new(0, 1);

/// What the server knows about itself.
struct Status {
    served: u64,
    led: bool,
}

impl Status {
    fn json<'a>(&self, out: &'a mut [u8]) -> Result<&'a str, json::JsonError> {
        let mut writer = json::Writer::new(out);
        writer.begin_object()?;
        writer.key("served")?;
        writer.uint(self.served)?;
        writer.key("led")?;
        writer.boolean(self.led)?;
        writer.key("name")?;
        writer.string("hermes \"http\" sample")?;
        writer.end_object()?;
        writer.finish()
    }

    fn answer<'a>(&mut self, request: &Request<'a>, reply: &'a mut [u8]) -> Answer<'a> {
        self.served += 1;
        match (request.method, request.target) {
            ("GET", "/") => ok("text/html", PAGE.as_bytes()),
            ("GET", "/status") => match self.json(reply) {
                Ok(text) => ok("application/json", text.as_bytes()),
                Err(_) => error(500, "Internal Server Error"),
            },
            ("POST", "/led") => match request.body {
                b"on" | b"off" => {
                    self.led = request.body == b"on";
                    ok("text/plain", b"done")
                }
                _ => error(400, "Bad Request"),
            },
            _ => error(404, "Not Found"),
        }
    }
}

fn ok<'a>(content_type: &'a str, body: &'a [u8]) -> Answer<'a> {
    Answer {
        status: 200,
        reason: "OK",
        content_type,
        body,
    }
}

fn error(status: u16, reason: &str) -> Answer<'_> {
    Answer {
        status,
        reason,
        content_type: "text/plain",
        body: reason.as_bytes(),
    }
}

/// Answers one connection at a time, for as many as the client makes.
fn server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT), 2).unwrap();
    READY.give();
    let mut status = Status { served: 0, led: false };
    let mut body = [0; 256];
    let mut reply = [0; 256];
    for _ in REQUESTS {
        http::serve_one(
            &listener,
            &mut body,
            &mut reply,
            |request, reply| status.answer(request, reply),
            WAIT,
        )
        .unwrap();
    }
}

hermes::thread!(SERVER, stack = 16384, priority = 12, server);

fn entry() {
    println!("Hermes HTTP server sample, on port {}", PORT);
    SERVER.start();
    READY.take(WAIT).unwrap();
    let server = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT);
    let mut out = [0; 512];
    for (method, path, body) in REQUESTS {
        let response = http::request(server, method, "localhost", path, body.as_bytes(), &mut out, WAIT).unwrap();
        let text = core::str::from_utf8(&out[..response.length]).unwrap_or("<not text>");
        println!("{} {} -> {}: {}", method, path, response.status, text);
    }
    SERVER.join();
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
