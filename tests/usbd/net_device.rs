//! A USB network device for another machine: CDC ECM or NCM, as Kconfig says, on usbredir's controller,
//! whose bus is the board's second UART. It's 192.0.2.2/24 on that link, the host 192.0.2.1. It pings the
//! host once the host's up, and runs a TCP echo server on port 7: what comes back is what was sent.
//!
//! Its console says what the link's counted, every second once something's come, so that the test can see
//! that blocks of more than one frame went both ways.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::socket::{TcpListener, TcpStream};
use hermes::println;
use hermes::sync::Semaphore;
use hermes::time::{self, Timeout};
use hermes::usbd::{self, Identity, Speed};

const OURS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const HOST: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

#[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
mod link {
    pub const NAME: &str = "ecm";
    pub fn get() -> &'static hermes::usbd::cdc_ecm::Link {
        hermes::usbd::cdc_ecm::link()
    }
    pub fn report() {
        let counts = get().counts();
        hermes::println!(
            "ecm: {} frames in, {} out, {} dropped, {} padding bytes taken off, filter {:#x}",
            counts.received,
            counts.sent,
            counts.dropped,
            counts.padding_removed,
            get().packet_filter()
        );
        if counts.padding_removed > 0 {
            hermes::println!("ecm: the byte Linux sends after whole packets taken off");
        }
    }
}

#[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
mod link {
    pub const NAME: &str = "ncm";
    pub fn get() -> &'static hermes::usbd::cdc_ncm::Link {
        hermes::usbd::cdc_ncm::link()
    }
    pub fn report() {
        let counts = get().counts();
        hermes::println!(
            "ncm: {} frames in, {} out, {} dropped; {} blocks in, {} of several frames; {} blocks out, {} of several; {} bad blocks, {} bad datagrams; input size {}",
            counts.link.received,
            counts.link.sent,
            counts.link.dropped,
            counts.blocks_received,
            counts.multiple_received,
            counts.blocks_sent,
            counts.multiple_sent,
            counts.bad_blocks,
            counts.bad_datagrams,
            get().in_limit()
        );
        if counts.multiple_received > 0 && counts.multiple_sent > 0 {
            hermes::println!("ncm: blocks of several frames both ways");
        }
    }
}

static SERVING: Semaphore = Semaphore::new(0, 1);

fn echo(mut stream: TcpStream) {
    let mut buffer = [0u8; 1024];
    let mut total = 0usize;
    loop {
        match stream.read(&mut buffer, Timeout::from_millis(30_000)) {
            Ok(0) | Err(_) => break,
            Ok(length) => {
                total += length;
                if stream
                    .write_all(&buffer[..length], Timeout::from_millis(30_000))
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    let _ = stream.shutdown();
    println!("{}: echoed {} bytes", link::NAME, total);
}

fn server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(OURS), 7), 2).unwrap();
    SERVING.give();
    loop {
        if let Ok((stream, peer)) = listener.accept(Timeout::Forever) {
            println!("{}: a connection from {}", link::NAME, peer);
            echo(stream);
        }
    }
}

hermes::thread!(SERVER, stack = 8192, priority = 10, server);

fn entry() {
    usbd::enable(Identity::zephyr(0x0002, "Hermes USB network"), Speed::High).unwrap();
    let interface = hermes::net::attach_device(link::get()).unwrap();
    interface
        .set_ipv4(Some(Ipv4Config {
            address: OURS,
            prefix: 24,
            gateway: None,
            dns: None,
        }))
        .unwrap();
    SERVER.start();
    let _ = SERVING.take(Timeout::Forever);
    println!("{}: enabled", link::NAME);
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured at address {:?}", usbd::address());
    while !link::get().is_up() {
        time::sleep(10);
    }
    println!("{}: the host started the link", link::NAME);
    // The host has to have its address before it answers.
    let mut pinged = false;
    loop {
        if !pinged {
            if let Ok(micros) = hermes::net::ping(IpAddr::V4(HOST), 56, Timeout::from_millis(500)) {
                println!("{}: pinged the host in {} ms", link::NAME, micros);
                pinged = true;
            }
        } else {
            time::sleep(1_000);
        }
        link::report();
        println!(
            "usbredir: {:?}, holding {}, {} overruns",
            hermes::usbd::usbredir::counts(),
            hermes::usbd::usbredir::is_holding(),
            hermes::usbd::usbredir::overruns()
        );
    }
}

hermes::main!(entry);
