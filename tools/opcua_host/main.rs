//! kcore's OPC UA server with the sample's plant, on the host's own TCP, for a client to be tried against it
//! without QEMU: `opcua_host PORT`. It prints `listening on PORT`, serves one connection after another, and
//! exits when a client writes "stop" to Plant.Mode.

use hermes_kcore::opcua::binary::UNIX_EPOCH;
use hermes_kcore::opcua::server::{BUFFER, Config, Outcome, Server};
use hermes_kcore::opcua::space::{AddressSpace, Stored};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, SystemTime};

#[path = "../../samples/opcua_server/plant.rs"]
mod plant;

fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap();
    UNIX_EPOCH + (since.as_nanos() / 100) as i64
}

fn read_message(stream: &mut TcpStream, buffer: &mut [u8]) -> std::io::Result<Option<usize>> {
    match stream.read_exact(&mut buffer[..8]) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let length = u32::from_le_bytes(buffer[4..8].try_into().unwrap()) as usize;
    if !(8..=BUFFER).contains(&length) {
        return Ok(Some(8));
    }
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.read_exact(&mut buffer[8..length])?;
    Ok(Some(length))
}

fn main() {
    let port: u16 = std::env::args().nth(1).and_then(|p| p.parse().ok()).unwrap_or(4840);
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let url: &'static str = Box::leak(format!("opc.tcp://127.0.0.1:{port}").into_boxed_str());
    let config = Config {
        endpoint_url: url,
        application_name: "Hermes OPC UA server",
        product_uri: "urn:hermes",
        manufacturer: "Hermes",
        software_version: "0.0.0",
    };
    let mut space = AddressSpace::<48>::new(plant::NAMESPACE_URI, plant::APPLICATION_URI);
    let plant = plant::build(&mut space);
    let mut server = Server::new(space, config, now(), 0x1234_5678);
    println!("listening on {port}");
    let mut rx = vec![0; BUFFER];
    let mut tx = vec![0; BUFFER];
    let mut last_step = now();
    loop {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_nodelay(true).unwrap();
        loop {
            stream.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let mut first = [0; 1];
            match stream.peek(&mut first) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    while now() - last_step >= 1_000_000 {
                        last_step += 1_000_000;
                        plant.step(&mut server.space, now());
                    }
                    while let Some(n) = server.poll(now(), &mut tx) {
                        stream.write_all(&tx[..n]).unwrap();
                    }
                    continue;
                }
                Err(_) => break,
            }
            let Ok(Some(length)) = read_message(&mut stream, &mut rx) else {
                break;
            };
            match server.receive(now(), &rx[..length], &mut tx) {
                Outcome::Reply(n) => stream.write_all(&tx[..n]).unwrap(),
                Outcome::Close(n) => {
                    let _ = stream.write_all(&tx[..n]);
                    break;
                }
                Outcome::Nothing => {}
            }
        }
        server.disconnected();
        if matches!(server.space.get(plant.mode), Some(Stored::String(mode)) if mode.as_str() == "stop") {
            return;
        }
    }
}
