//! A real network interface on QEMU's slirp, virtio's or Intel's, with the far end being the host's own sockets: DHCP from
//! slirp's server, ICMP to its gateway, and TCP and UDP to `tools/net_peer` through it, in both directions.
//! Every byte is checked here and there, with what each end makes of it compared at the end.
#![no_std]
#![no_main]

use hermes::crc::crc32_ieee_update;
use hermes::net::socket::{SocketError, TcpListener, UdpSocket};
use hermes::sync::Semaphore;

include!("common.rs");

const GUEST_ECHO_PORT: u16 = 8080;
const GUEST_UDP_PORT: u16 = 9000;
const GUEST_FLOOD_PORT: u16 = 9001;

fn digits(line: &str, key: &str) -> u32 {
    let (_, rest) = line.split_once(key).unwrap();
    u32::from_str_radix(rest.split(' ').next().unwrap(), 16).unwrap()
}

/// Reads a stream it's told about from the peer's source, with the peer's own checksum at the end.
fn take_from_source(address: SocketAddr, length: usize, seed: u32) {
    let mut stream = TcpStream::connect(address, LONG).unwrap();
    let mut request = [0; 32];
    let request = format_into(&mut request, format_args!("{length} {seed}\n"));
    stream.write_all(request.as_bytes(), LONG).unwrap();
    let mut expected = Stream::new(seed);
    let mut crc = 0;
    let mut left = length;
    let mut buffer = [0; 1460];
    let mut compare = [0; 1460];
    while left > 0 {
        let size = buffer.len().min(left);
        let count = stream.read(&mut buffer[..size], LONG).unwrap();
        assert_ne!(count, 0, "it ended with {left} to go");
        expected.fill(&mut compare[..count]);
        assert_eq!(buffer[..count], compare[..count], "with {left} to go");
        crc = crc32_ieee_update(crc, &buffer[..count]);
        left -= count;
    }
    let mut tail = [0; 64];
    let mut got = 0;
    loop {
        let count = stream.read(&mut tail[got..], LONG).unwrap();
        if count == 0 {
            break;
        }
        got += count;
    }
    let line = core::str::from_utf8(&tail[..got]).unwrap().trim();
    assert_eq!(digits(line, "crc="), crc, "{line}");
}

/// Sends a stream to the peer's sink, which checks it and says what it made of it.
fn give_to_sink(address: SocketAddr, length: usize, seed: u32) {
    let mut stream = TcpStream::connect(address, LONG).unwrap();
    let mut request = [0; 32];
    let request = format_into(&mut request, format_args!("{length} {seed}\n"));
    stream.write_all(request.as_bytes(), LONG).unwrap();
    let mut source = Stream::new(seed);
    let mut crc = 0;
    let mut left = length;
    let mut buffer = [0; 2000];
    while left > 0 {
        let size = buffer.len().min(left);
        source.fill(&mut buffer[..size]);
        crc = crc32_ieee_update(crc, &buffer[..size]);
        stream.write_all(&buffer[..size], LONG).unwrap();
        left -= size;
    }
    let mut tail = [0; 64];
    let mut got = 0;
    while !tail[..got].contains(&b'\n') {
        let count = stream.read(&mut tail[got..], LONG).unwrap();
        assert_ne!(count, 0);
        got += count;
    }
    let line = core::str::from_utf8(&tail[..got]).unwrap().trim();
    assert_eq!(digits(line, "crc="), crc, "{line}");
    let (_, count) = line.split_once("n=").unwrap();
    assert_eq!(count.parse::<usize>().unwrap(), length);
}

hermes::thread!(FULL_DUPLEX_SENDER, stack = 32768, priority = 15, full_duplex_sender);
hermes::thread!(ECHO_SERVER, stack = 32768, priority = 15, echo_server);
static SENDER_ADDRESS: Locked<Option<SocketAddr>> = Locked::new(None);
static SENDER_DONE: Semaphore = Semaphore::new(0, 1);
static ECHO_READY: Semaphore = Semaphore::new(0, 1);

fn full_duplex_sender() {
    let address = SENDER_ADDRESS.lock(LONG).unwrap().unwrap();
    give_to_sink(address, 200_000, 11);
    SENDER_DONE.give();
}

/// One connection's worth: what comes is what goes back, and it's over when the other end says so.
fn echo_server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), GUEST_ECHO_PORT), 2).unwrap();
    ECHO_READY.give();
    let (mut stream, _) = listener.accept(LONG).unwrap();
    let mut buffer = [0; 2048];
    loop {
        let count = stream.read(&mut buffer, LONG).unwrap();
        if count == 0 {
            break;
        }
        stream.write_all(&buffer[..count], LONG).unwrap();
    }
}

hermes::ktest! {
    fn dhcp_gets_what_qemu_hands_out() {
        let config = interface().ipv4().unwrap();
        // These are the defaults of `-netdev user`, which QEMU documents.
        assert_eq!(config.address, Ipv4Addr::new(10, 0, 2, 15));
        assert_eq!(config.prefix, 24);
        assert_eq!(config.gateway, Some(Ipv4Addr::new(10, 0, 2, 2)));
        assert_eq!(config.dns, Some(Ipv4Addr::new(10, 0, 2, 3)));
        assert_eq!(hermes::net::dns_server(), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3))));
    }

    fn the_gateway_answers_a_ping() {
        let _ = interface();
        for length in [0, 1, 32, 1000, 1400] {
            hermes::net::ping(HOST, length, LONG).unwrap();
        }
        // And by then it's learned where that is, from ARP.
        assert_eq!(interface().neighbour_v4(Ipv4Addr::new(10, 0, 2, 2)), Some([0x52, 0x55, 0x0a, 0x00, 0x02, 0x02]));
    }

    fn the_dns_address_answers_a_ping_too() {
        let _ = interface();
        hermes::net::ping(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)), 32, LONG).unwrap();
    }

    fn nobody_at_an_address_means_no_answer() {
        let _ = interface();
        assert_eq!(
            hermes::net::ping(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 200)), 32, Timeout::from_millis(500)),
            Err(SocketError::TimedOut)
        );
    }

    fn a_connection_echoes_every_size() {
        let mut stream = TcpStream::connect(service("echo"), LONG).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut sent = [0; 3000];
        let mut got = [0; 3000];
        let mut source = Stream::new(5);
        for size in [1, 2, 3, 100, 535, 536, 537, 1459, 1460, 1461, 2920, 3000] {
            source.fill(&mut sent[..size]);
            stream.write_all(&sent[..size], LONG).unwrap();
            assert_eq!(stream.read_full(&mut got[..size], LONG), Ok(size));
            assert_eq!(got[..size], sent[..size], "{size}");
        }
    }

    fn a_megabyte_from_the_host_arrives_whole() {
        take_from_source(service("source"), 1 << 20, 1);
    }

    fn a_megabyte_to_the_host_arrives_whole() {
        give_to_sink(service("sink"), 1 << 20, 2);
    }

    fn both_ways_at_once_arrive_whole() {
        *SENDER_ADDRESS.lock(LONG).unwrap() = Some(service("sink"));
        FULL_DUPLEX_SENDER.start();
        take_from_source(service("source"), 200_000, 12);
        SENDER_DONE.take(LONG).unwrap();
    }

    fn the_host_connecting_in_gets_its_stream_back() {
        let _ = interface();
        ECHO_SERVER.start();
        ECHO_READY.take(LONG).unwrap();
        let mut answer = [0; 64];
        let mut question = [0; 64];
        // Long enough to go round this end's buffers several times.
        let text = format_into(&mut question, format_args!("connect {GUEST_ECHO_PORT} 300000 21"));
        let reply = ask(text, &mut answer);
        assert!(reply.starts_with("ok crc="), "{reply}");
    }

    fn a_datagram_goes_there_and_back() {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
        let echo = service("udp");
        let mut out = [0; 64];
        for round in 0..10u8 {
            let data = [round; 40];
            socket.send_to(&data, echo, LONG).unwrap();
            let (count, from) = socket.recv_from(&mut out, LONG).unwrap();
            assert_eq!(from, echo);
            assert_eq!(out[..count], data);
        }
    }

    fn a_datagram_longer_than_the_mtu_is_fragmented_both_ways() {
        // Slirp puts it back together, the host's own stack carries it whole, and slirp splits it up
        // again on the way back for this end to put back together.
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
        let echo = service("udp");
        let mut data = [0; 4000];
        Stream::new(31).fill(&mut data);
        let mut out = [0; 4096];
        socket.send_to(&data, echo, LONG).unwrap();
        let (count, _) = socket.recv_from(&mut out, LONG).unwrap();
        assert_eq!(count, data.len());
        assert_eq!(out[..count], data);
        assert!(hermes::net::stats().reassembled > 0, "it should have come back in pieces");
    }

    fn the_host_can_send_a_datagram_in() {
        let _ = interface();
        UDP_ANSWERER.start();
        UDP_READY.take(LONG).unwrap();
        let mut answer = [0; 64];
        let mut question = [0; 64];
        let text = format_into(&mut question, format_args!("udp-in {GUEST_UDP_PORT} knock"));
        assert_eq!(ask(text, &mut answer), "knock");
        UDP_SENT.store(true, Ordering::Relaxed);
    }

    fn a_flood_from_the_host_doesnt_starve_anything_and_is_over_when_it_is_over() {
        let _sink = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), GUEST_FLOOD_PORT)).unwrap();
        let mut answer = [0; 32];
        let mut question = [0; 32];
        let text = format_into(&mut question, format_args!("flood {GUEST_FLOOD_PORT}"));
        assert_eq!(ask(text, &mut answer), "ok");
        let before = hermes::net::stats().frames_in;
        WORKER.start();
        WORK_DONE.take(LONG).unwrap();
        // However the host's going, it's sending for as long as this takes: there's no saying how many.
        let mut waited = 0;
        while hermes::net::stats().frames_in == before {
            hermes::thread::sleep(10);
            waited += 1;
            assert!(waited < 6000, "no flood ever arrived");
        }
        let text = format_into(&mut question, format_args!("stop-flood {GUEST_FLOOD_PORT}"));
        assert_eq!(ask(text, &mut answer), "ok");
        // And it's no different afterwards.
        take_from_source(service("source"), 50_000, 66);
    }

    fn a_closed_port_on_the_host_refuses_the_connection() {
        let mut answer = [0; 16];
        let port: u16 = ask("closed", &mut answer).parse().unwrap();
        assert_eq!(TcpStream::connect(SocketAddr::new(HOST, port), LONG).err(), Some(SocketError::Refused));
    }

    fn ipv6_comes_from_what_qemu_advertises() {
        let interface = interface();
        // Its own prefix, and slirp's only other offering is the address it answers on.
        let address = interface
            .wait_for_ipv6(LONG, |address| address.segments()[0] == 0xfec0)
            .unwrap();
        let link_local = interface.mac();
        let mut expected = address.octets();
        expected[8] = link_local[0] ^ 2;
        assert_eq!(address.octets(), expected);
        assert_eq!(interface.ipv6_router(), Some(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2)));
    }

    fn the_ipv6_gateway_answers_a_ping_found_by_neighbour_discovery() {
        let interface = interface();
        interface.wait_for_ipv6(LONG, |address| address.segments()[0] == 0xfec0).unwrap();
        hermes::net::ping(HOST6, 32, LONG).unwrap();
        hermes::net::ping(IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2)), 32, LONG).unwrap();
        assert_eq!(
            interface.neighbour_v6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2)),
            Some([0x52, 0x56, 0, 0, 0, 2])
        );
    }

    fn a_connection_over_ipv6_echoes() {
        let interface = interface();
        interface.wait_for_ipv6(LONG, |address| address.segments()[0] == 0xfec0).unwrap();
        if !host_has_ipv6() {
            hermes::println!("The host has no ::1, so there's nothing to connect to.");
            return;
        }
        let mut stream = TcpStream::connect(SocketAddr::new(HOST6, port_of("echo")), LONG).unwrap();
        let mut sent = [0; 4000];
        Stream::new(44).fill(&mut sent);
        let mut got = [0; 4000];
        stream.write_all(&sent, LONG).unwrap();
        assert_eq!(stream.read_full(&mut got, LONG), Ok(sent.len()));
        assert_eq!(got, sent);
        take_from_source(SocketAddr::new(HOST6, port_of("source")), 100_000, 3);
        give_to_sink(SocketAddr::new(HOST6, port_of("sink")), 100_000, 4);
    }

    fn a_datagram_over_ipv6_goes_there_and_back() {
        let interface = interface();
        interface.wait_for_ipv6(LONG, |address| address.segments()[0] == 0xfec0).unwrap();
        if !host_has_ipv6() {
            return;
        }
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)).unwrap();
        let echo = SocketAddr::new(HOST6, port_of("udp"));
        socket.send_to(b"over six", echo, LONG).unwrap();
        let mut out = [0; 16];
        let (count, from) = socket.recv_from(&mut out, LONG).unwrap();
        assert_eq!(&out[..count], b"over six");
        assert_eq!(from, echo);
    }

    // Intel's, Cadence's and SMSC's controllers interrupt for what comes in, as the devicetree says: all of the
    // above has happened with them doing so. Virtio's is only looked at.
    fn a_controller_with_an_interrupt_has_had_it() {
        let _ = interface();
        let device = hermes::device::get("eth0").unwrap();
        let ethernet = hermes_drivers::ethernet::of(device).unwrap();
        // And its link is up, by whatever it asks: STATUS, or its PHY.
        assert!(ethernet.link_up());
        let interrupts = ethernet.interrupts();
        if cfg!(any(CONFIG_ETH_E1000, CONFIG_ETH_E1000E, CONFIG_ETH_IGB, CONFIG_ETH_XLNX_GEM, CONFIG_ETH_SMSC911X)) {
            assert!(interrupts > 10, "only {interrupts} interrupts");
            hermes::println!("{interrupts} interrupts");
        } else {
            assert_eq!(interrupts, 0);
        }
    }
}

static WORK_DONE: Semaphore = Semaphore::new(0, 1);
hermes::thread!(WORKER, stack = 4096, priority = 25, worker);

fn worker() {
    let mut state = 1u32;
    for _ in 0..20_000_000 {
        state = core::hint::black_box(state.wrapping_mul(31).wrapping_add(7));
    }
    WORK_DONE.give();
}

static UDP_READY: Semaphore = Semaphore::new(0, 1);
hermes::thread!(UDP_ANSWERER, stack = 8192, priority = 15, udp_answerer);

/// What's sent in is sent back to where it came from, once.
fn udp_answerer() {
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), GUEST_UDP_PORT)).unwrap();
    UDP_READY.give();
    let mut buffer = [0; 64];
    let (count, from) = socket.recv_from(&mut buffer, LONG).unwrap();
    socket.send_to(&buffer[..count], from, LONG).unwrap();
    // It's going out when this goes, and dropping the socket would take it with it.
    while !UDP_SENT.load(Ordering::Relaxed) {
        hermes::thread::sleep(10);
    }
}

static UDP_SENT: AtomicBool = AtomicBool::new(false);

hermes::ktest_main!("net_slirp");
