//! The sockets, going round loopback with no device at all, so that they run on everything including
//! the simulator. That's blocking, timeouts, readiness and running out, as the far end's the same stack.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes::net::socket::{SocketError, TcpListener, TcpStream, UdpSocket};
use hermes::net::{READABLE, WRITABLE};
use hermes::poll::{self, PollError};
use hermes::sync::Semaphore;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);
const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const ANY: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

fn local(port: u16) -> SocketAddr {
    SocketAddr::new(LOCAL, port)
}

fn any(port: u16) -> SocketAddr {
    SocketAddr::new(ANY, port)
}

/// A number per byte that depends on where it is and on the seed, so nothing passes for anything else.
fn pattern(seed: u32, at: usize) -> u8 {
    let mixed = (at as u32).wrapping_mul(2_654_435_761) ^ seed.wrapping_mul(40_503);
    (mixed >> 11) as u8
}

hermes::thread!(ECHO_THREAD, stack = 16384, priority = 15, echo_server);
hermes::thread!(SENDER_THREAD, stack = 16384, priority = 15, sender);

const ECHO_PORT: u16 = 7000;
const STREAM_PORT: u16 = 7001;
const TRANSFER: usize = 200_000;
static ECHO_READY: Semaphore = Semaphore::new(0, 1);
static SENDER_DONE: Semaphore = Semaphore::new(0, 1);

/// Echoes what comes on connection after connection, until told to stop by a connection with "stop" on it.
fn echo_server() {
    let listener = TcpListener::bind(any(ECHO_PORT), 2).unwrap();
    ECHO_READY.give();
    loop {
        let (mut stream, _) = listener.accept(Timeout::Forever).unwrap();
        let mut buffer = [0; 1024];
        loop {
            let count = stream.read(&mut buffer, LONG).unwrap();
            if count == 0 {
                break;
            }
            if &buffer[..count] == b"stop" {
                return;
            }
            stream.write_all(&buffer[..count], LONG).unwrap();
        }
    }
}

/// Sends a long stream and closes.
fn sender() {
    let (mut stream, _) = {
        let listener = TcpListener::bind(any(STREAM_PORT), 1).unwrap();
        ECHO_READY.give();
        listener.accept(LONG).unwrap()
    };
    let mut buffer = [0; 3000];
    let mut at = 0;
    while at < TRANSFER {
        let size = buffer.len().min(TRANSFER - at);
        for (offset, byte) in buffer[..size].iter_mut().enumerate() {
            *byte = pattern(3, at + offset);
        }
        stream.write_all(&buffer[..size], LONG).unwrap();
        at += size;
    }
    drop(stream);
    SENDER_DONE.give();
}

fn start_echo_once() {
    static STARTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if !STARTED.swap(true, core::sync::atomic::Ordering::Relaxed) {
        ECHO_THREAD.start();
        ECHO_READY.take(LONG).unwrap();
    }
}

hermes::ktest! {
    fn a_datagram_goes_round_and_says_who_it_is_from() {
        let receiver = UdpSocket::bind(any(5000)).unwrap();
        let sender = UdpSocket::bind(any(5001)).unwrap();
        sender.send_to(b"hello", local(5000), LONG).unwrap();
        let mut out = [0; 16];
        let (count, from) = receiver.recv_from(&mut out, LONG).unwrap();
        assert_eq!(&out[..count], b"hello");
        assert_eq!(from, local(5001));
    }

    fn a_datagram_goes_round_on_ipv6_too() {
        let localhost = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let receiver = UdpSocket::bind(SocketAddr::new(localhost, 5002)).unwrap();
        let sender = UdpSocket::bind(SocketAddr::new(localhost, 5003)).unwrap();
        sender.send_to(b"six", SocketAddr::new(localhost, 5002), LONG).unwrap();
        let mut out = [0; 16];
        let (count, from) = receiver.recv_from(&mut out, LONG).unwrap();
        assert_eq!(&out[..count], b"six");
        assert_eq!(from, SocketAddr::new(localhost, 5003));
    }

    fn receiving_with_nothing_there_says_so() {
        let socket = UdpSocket::bind(any(5004)).unwrap();
        let mut out = [0; 16];
        assert_eq!(socket.recv_from(&mut out, Timeout::NoWait).unwrap_err(), SocketError::WouldBlock);
        assert_eq!(socket.recv_from(&mut out, Timeout::from_millis(20)).unwrap_err(), SocketError::TimedOut);
    }

    fn a_port_in_use_is_refused_until_it_is_let_go_of() {
        let first = UdpSocket::bind(any(5005)).unwrap();
        assert_eq!(UdpSocket::bind(any(5005)).err(), Some(SocketError::AddressInUse));
        drop(first);
        assert!(UdpSocket::bind(any(5005)).is_ok());
    }

    fn sockets_run_out_and_come_back() {
        let mut held = [const { None }; 16];
        let mut count = 0;
        let error = loop {
            match UdpSocket::bind(any(0)) {
                Ok(socket) => {
                    held[count] = Some(socket);
                    count += 1;
                }
                Err(error) => break error,
            }
        };
        assert_eq!(error, SocketError::NoSockets);
        assert!(count > 0 && count < 16);
        held[0] = None;
        assert!(UdpSocket::bind(any(0)).is_ok());
    }

    fn nobody_listening_refuses_the_connection() {
        assert_eq!(TcpStream::connect(local(6999), LONG).err(), Some(SocketError::Refused));
    }

    fn data_goes_there_and_back_on_a_connection() {
        start_echo_once();
        let mut stream = TcpStream::connect(local(ECHO_PORT), LONG).unwrap();
        assert_eq!(stream.peer_addr(), Some(local(ECHO_PORT)));
        assert_eq!(stream.local_addr().map(|a| a.ip()), Some(LOCAL));
        let mut out = [0; 64];
        for round in 0..100u32 {
            let size = 1 + (round as usize * 7) % 64;
            let mut data = [0; 64];
            for (at, byte) in data[..size].iter_mut().enumerate() {
                *byte = pattern(round, at);
            }
            stream.write_all(&data[..size], LONG).unwrap();
            assert_eq!(stream.read_full(&mut out[..size], LONG), Ok(size));
            assert_eq!(out[..size], data[..size]);
        }
    }

    fn reading_with_nothing_there_says_so_and_a_timeout_runs_out() {
        start_echo_once();
        let mut stream = TcpStream::connect(local(ECHO_PORT), LONG).unwrap();
        let mut out = [0; 8];
        assert_eq!(stream.read(&mut out, Timeout::NoWait), Err(SocketError::WouldBlock));
        assert_eq!(stream.read(&mut out, Timeout::from_millis(30)), Err(SocketError::TimedOut));
    }

    fn a_long_stream_arrives_whole_past_the_size_of_any_buffer() {
        SENDER_THREAD.start();
        ECHO_READY.take(LONG).unwrap();
        let mut stream = TcpStream::connect(local(STREAM_PORT), LONG).unwrap();
        let mut total = 0;
        let mut buffer = [0; 1537];
        loop {
            let count = stream.read(&mut buffer, LONG).unwrap();
            if count == 0 {
                break;
            }
            for (offset, byte) in buffer[..count].iter().enumerate() {
                assert_eq!(*byte, pattern(3, total + offset), "at {}", total + offset);
            }
            total += count;
        }
        assert_eq!(total, TRANSFER);
        SENDER_DONE.take(LONG).unwrap();
    }

    fn the_end_of_a_stream_reads_as_nothing_every_time() {
        let listener = TcpListener::bind(any(7002), 1).unwrap();
        let mut client = TcpStream::connect(local(7002), LONG).unwrap();
        let (mut server, peer) = listener.accept(LONG).unwrap();
        assert_eq!(peer.ip(), LOCAL);
        client.write_all(b"bye", LONG).unwrap();
        client.shutdown().unwrap();
        let mut out = [0; 8];
        assert_eq!(server.read_full(&mut out[..3], LONG), Ok(3));
        assert_eq!(server.read(&mut out, LONG), Ok(0));
        assert_eq!(server.read(&mut out, LONG), Ok(0));
        // It can still talk the other way, as only one end has finished.
        server.write_all(b"ok", LONG).unwrap();
        assert_eq!(client.read_full(&mut out[..2], LONG), Ok(2));
        assert_eq!(&out[..2], b"ok");
    }

    fn being_reset_shows_on_the_other_end() {
        let listener = TcpListener::bind(any(7003), 1).unwrap();
        let client = TcpStream::connect(local(7003), LONG).unwrap();
        let (mut server, _) = listener.accept(LONG).unwrap();
        client.abort();
        let mut out = [0; 8];
        assert_eq!(server.read(&mut out, LONG), Err(SocketError::Reset));
        assert_eq!(server.write(b"x", LONG), Err(SocketError::Reset));
    }

    fn closing_with_nothing_unread_finishes_properly_and_frees_the_socket() {
        let before = hermes::net::tcp_sockets_in_use();
        {
            let listener = TcpListener::bind(any(7004), 1).unwrap();
            let client = TcpStream::connect(local(7004), LONG).unwrap();
            let (server, _) = listener.accept(LONG).unwrap();
            drop(client);
            drop(server);
        }
        // TIME-WAIT is a second and a half.
        let mut left = 200;
        while hermes::net::tcp_sockets_in_use() > before {
            hermes::thread::sleep(50);
            left -= 1;
            assert!(left > 0, "they never went");
        }
    }

    fn a_listener_with_nothing_for_it_times_out() {
        let listener = TcpListener::bind(any(7005), 1).unwrap();
        assert_eq!(listener.accept(Timeout::NoWait).err(), Some(SocketError::WouldBlock));
        assert_eq!(listener.accept(Timeout::from_millis(20)).err(), Some(SocketError::TimedOut));
    }

    fn a_socket_can_be_polled_along_with_a_semaphore() {
        static OTHER: Semaphore = Semaphore::new(0, 1);
        let receiver = UdpSocket::bind(any(5006)).unwrap();
        let sender = UdpSocket::bind(any(5007)).unwrap();
        let mut events = [receiver.poll_event(READABLE), poll::PollEvent::semaphore(&OTHER)];
        assert_eq!(poll::poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        assert_eq!(poll::poll(&mut events, Timeout::from_millis(10)), Err(PollError::TimedOut));
        OTHER.give();
        assert_eq!(poll::poll(&mut events, LONG), Ok(1));
        assert!(!events[0].is_ready());
        assert!(events[1].is_ready());
        OTHER.take(Timeout::NoWait).unwrap();
        sender.send_to(b"now", local(5006), LONG).unwrap();
        let mut events = [receiver.poll_event(READABLE), poll::PollEvent::semaphore(&OTHER)];
        assert_eq!(poll::poll(&mut events, LONG), Ok(1));
        assert!(events[0].is_ready());
        let mut out = [0; 8];
        assert_eq!(receiver.recv_from(&mut out, Timeout::NoWait).unwrap().0, 3);
        // And reading it stops it being ready.
        let mut events = [receiver.poll_event(READABLE)];
        assert_eq!(poll::poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
    }

    fn a_connection_can_be_polled_for_data_and_for_room() {
        let listener = TcpListener::bind(any(7006), 1).unwrap();
        let mut client = TcpStream::connect(local(7006), LONG).unwrap();
        let mut events = [listener.poll_event()];
        assert_eq!(poll::poll(&mut events, LONG), Ok(1));
        let (mut server, _) = listener.accept(LONG).unwrap();
        let mut events = [client.poll_event(READABLE)];
        assert_eq!(poll::poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        server.write_all(b"data", LONG).unwrap();
        assert_eq!(poll::poll(&mut events, LONG), Ok(1));
        // Fill it until there's no room, with nobody reading, and it says so.
        let mut events = [client.poll_event(WRITABLE)];
        assert_eq!(poll::poll(&mut events, LONG), Ok(1));
        let block = [0; 1024];
        loop {
            match client.write(&block, Timeout::NoWait) {
                Ok(_) => {}
                Err(SocketError::WouldBlock) => break,
                Err(other) => panic!("{other:?}"),
            }
        }
        let mut events = [client.poll_event(WRITABLE)];
        assert_eq!(poll::poll(&mut events, Timeout::NoWait), Err(PollError::WouldBlock));
        // Once the far end reads, there's room again.
        let mut out = [0; 8192];
        let mut waited = 0;
        loop {
            let _ = server.read(&mut out, Timeout::from_millis(5));
            let mut events = [client.poll_event(WRITABLE)];
            match poll::poll(&mut events, Timeout::from_millis(5)) {
                Ok(_) => break,
                Err(_) => {
                    waited += 1;
                    assert!(waited < 2000, "no room ever came");
                }
            }
        }
    }

    fn an_address_of_nowhere_is_no_route() {
        let nowhere = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 80);
        assert_eq!(TcpStream::connect(nowhere, LONG).err(), Some(SocketError::NoRoute));
    }

    fn a_ping_of_itself_comes_back() {
        assert!(hermes::net::ping(LOCAL, 32, LONG).is_ok());
        assert!(hermes::net::ping(IpAddr::V6(Ipv6Addr::LOCALHOST), 32, LONG).is_ok());
    }
}

hermes::ktest_main!("net_loopback");
