//! PPP on the modem UART for a Linux machine at the other end of the line, whose pppd is started once for each link
//! this makes: see `linux_ppp.sh`, which says what each is for. On every link this answers what Linux asks of it: pings,
//! TCP's echo port, and `stop` by UDP to port 7000, at which it's this end that ends the link.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::ppp::{self, Failure, Phase};
use hermes::net::socket::{TcpListener, TcpStream, UdpSocket};
use hermes::println;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);

fn any(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
}

fn echo(mut stream: TcpStream) -> usize {
    let mut buffer = [0; 1024];
    let mut total = 0;
    while let Ok(length @ 1..) = stream.read(&mut buffer, LONG) {
        if stream.write_all(&buffer[..length], LONG).is_err() {
            break;
        }
        total += length;
    }
    let _ = stream.shutdown();
    total
}

fn server() {
    let listener = TcpListener::bind(any(7), 2).unwrap();
    loop {
        if let Ok((stream, peer)) = listener.accept(Timeout::Forever) {
            println!("ppp: echoed {} bytes to {}", echo(stream), peer);
        }
    }
}

hermes::thread!(SERVER, stack = 8192, priority = 10, server);

fn entry() {
    SERVER.start();
    let orders = UdpSocket::bind(any(7000)).unwrap();
    let mut number = 0;
    loop {
        let line = hermes::modem::uart::open().unwrap();
        ppp::start(line, b"hermes", b"secret").unwrap();
        let link = ppp::wait_up(Timeout::from_millis(120_000));
        // Linux may still be starting, and pppd not yet on the line, when LCP gives up asking.
        if ppp::stats().good_frames == 0 {
            continue;
        }
        number += 1;
        let link = match link {
            Ok(link) => link,
            Err(error) => {
                println!("ppp: {}: {:?}", number, error);
                continue;
            }
        };
        println!(
            "ppp: {}: up, {} to {}, DNS {:?}",
            number, link.local, link.peer, link.dns
        );
        if let Ok(rtt) = hermes::net::ping(IpAddr::V4(link.peer), 1000, LONG) {
            println!("ppp: {}: the far end answered a ping in {} ms", number, rtt);
        }
        let mut order = [0; 16];
        loop {
            if let Ok((length, _)) = orders.recv_from(&mut order, Timeout::from_millis(100))
                && &order[..length] == b"stop\n"
            {
                ppp::stop(LONG).unwrap();
                println!("ppp: {}: ended by this end", number);
                break;
            }
            match ppp::phase() {
                (Phase::Dead, Some(Failure::Terminated)) => {
                    println!("ppp: {}: ended by the far end", number);
                    break;
                }
                (Phase::Dead, why) => panic!("link {number} went down: {why:?}"),
                _ => {}
            }
        }
        println!(
            "ppp: {}: {:?}, {} overruns",
            number,
            ppp::stats(),
            hermes::modem::uart::overruns()
        );
    }
}

hermes::main!(entry);
