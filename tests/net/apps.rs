//! The application protocols, over real sockets through QEMU's slirp, each against something on the host:
//! Python's own HTTP server and client, slirp's TFTP server, and small servers in `tools/net_peer` for
//! DNS, SNTP, MQTT, CoAP and WebSocket. DNS is to the peer rather than to slirp's own forwarder, which
//! asks the host's configured servers, as there's no knowing what those would say with no internet.
#![no_std]
#![no_main]

use hermes::crc::crc32_ieee_update;
use hermes::net::coap;
use hermes::net::dns::{self, Family, ResolveError};
use hermes::net::http;
use hermes::net::mqtt::{self, Qos};
use hermes::net::sntp;
use hermes::net::socket::TcpListener;
use hermes::net::tftp::{self, TransferError};
use hermes::net::websocket::{WebSocket, WebSocketError};
use hermes::sync::Semaphore;
use hermes_kcore::net::dns::DnsError;

include!("common.rs");

const SLIRP_TFTP: SocketAddr = SocketAddr::new(HOST, 69);

fn dns_server() -> SocketAddr {
    service("dns")
}

hermes::thread!(HTTP_SERVER, stack = 32768, priority = 15, http_server);
static HTTP_READY: Semaphore = Semaphore::new(0, 1);
static HTTP_DONE: Semaphore = Semaphore::new(0, 1);
const HTTP_PORT: u16 = 8080;

/// As many requests as the peer's going to make: see `Peer.http_in`.
fn http_server() {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), HTTP_PORT), 2).unwrap();
    HTTP_READY.give();
    let mut body = [0; 16384];
    let mut reply = [0; 128];
    for _ in 0..3 {
        http::serve_one(
            &listener,
            &mut body,
            &mut reply,
            |request, reply| {
                if request.method == "GET" && request.target == "/from-host" {
                    let asked = request.head.headers.get("x-asked").unwrap_or("nobody");
                    let text = format_into(reply, format_args!("you asked for {} with {asked}", request.target));
                    http::Answer {
                        status: 200,
                        reason: "OK",
                        content_type: "text/plain",
                        body: text.as_bytes(),
                    }
                } else if request.method == "POST" {
                    let text = format_into(reply, format_args!("got {}", request.body.len()));
                    http::Answer {
                        status: 200,
                        reason: "OK",
                        content_type: "text/plain",
                        body: text.as_bytes(),
                    }
                } else {
                    http::Answer {
                        status: 404,
                        reason: "Not Found",
                        content_type: "text/plain",
                        body: b"no",
                    }
                }
            },
            LONG,
        )
        .unwrap();
    }
    HTTP_DONE.give();
}

hermes::ktest! {
    fn a_name_is_found() {
        let found = dns::resolve_at(dns_server(), "host.test", Family::V4, LONG).unwrap();
        assert_eq!(found, IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)));
    }

    fn a_name_is_found_for_ipv6() {
        let found = dns::resolve_at(dns_server(), "host.test", Family::V6, LONG).unwrap();
        assert_eq!(found, IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x10)));
    }

    fn an_alias_is_followed_to_its_address() {
        let found = dns::resolve_at(dns_server(), "alias.host.test", Family::V4, LONG).unwrap();
        assert_eq!(found, IpAddr::V4(Ipv4Addr::new(192, 0, 2, 11)));
    }

    fn a_name_nobody_has_is_said_to_be_so() {
        assert_eq!(
            dns::resolve_at(dns_server(), "nothing.test", Family::V4, LONG),
            Err(ResolveError::Dns(DnsError::NotFound))
        );
    }

    fn an_address_given_as_a_name_needs_no_asking() {
        assert_eq!(dns::resolve("10.0.0.1", Family::V4, Timeout::NoWait), Ok(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    }

    fn a_silent_server_is_given_up_on() {
        // Slirp's own port for a service nothing's answering at, with the host's loopback saying nothing.
        let nobody = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 77)), 53);
        assert_eq!(dns::resolve_at(nobody, "host.test", Family::V4, Timeout::from_millis(500)), Err(ResolveError::TimedOut));
    }

    fn the_time_is_what_the_host_says_it_is() {
        let time = sntp::query(service("sntp"), LONG).unwrap();
        let mut answer = [0; 32];
        let host_time: u64 = ask("time", &mut answer).parse().unwrap();
        // Asked for after, so it can't be later, and it isn't going to take this long however busy this is.
        assert!(time.seconds <= host_time, "{} then {host_time}", time.seconds);
        assert!(host_time - time.seconds < 100, "{} then {host_time}", time.seconds);
    }

    fn mqtt_publishes_and_gets_back_what_it_subscribes_to() {
        let mut client = mqtt::Client::<2048>::connect(service("mqtt"), b"hermes", 60, LONG).unwrap();
        client.subscribe(b"test/topic", Qos::AtLeastOnce, LONG).unwrap();
        client.publish(b"test/other", b"nobody hears this", Qos::AtMostOnce, LONG).unwrap();
        client.publish(b"test/topic", b"at most once", Qos::AtMostOnce, LONG).unwrap();
        let message = client.receive(LONG).unwrap().unwrap();
        assert_eq!(message.topic, b"test/topic");
        assert_eq!(message.payload, b"at most once");
        client.publish(b"test/topic", b"at least once", Qos::AtLeastOnce, LONG).unwrap();
        let message = client.receive(LONG).unwrap().unwrap();
        assert_eq!(message.payload, b"at least once");
        assert_eq!(client.receive(Timeout::from_millis(20)).unwrap(), None);
        client.disconnect(LONG).unwrap();
    }

    fn mqtt_keeps_the_connection_alive_with_nothing_to_say() {
        // Keep-alive of a second, with pings going at half that, for a few round trips of it.
        let mut client = mqtt::Client::<512>::connect(service("mqtt"), b"quiet", 1, LONG).unwrap();
        assert_eq!(client.receive(Timeout::from_millis(2500)).unwrap(), None);
        client.publish(b"still/here", b"yes", Qos::AtLeastOnce, LONG).unwrap();
        client.disconnect(LONG).unwrap();
    }

    fn coap_gets_an_answer() {
        let mut client = coap::Client::new(service("coap")).unwrap();
        let mut out = [0; 64];
        let (code, length) = client.request(coap::GET, "/hello", &[], &mut out, LONG).unwrap();
        assert_eq!(code, hermes_kcore::net::coap::Code(2, 5));
        assert_eq!(&out[..length], b"hello coap");
    }

    fn coap_posts_and_gets_a_body_back() {
        let mut client = coap::Client::new(service("coap")).unwrap();
        let mut out = [0; 256];
        let data = [0x42; 200];
        let (code, length) = client.request(coap::POST, "/echo", &data, &mut out, LONG).unwrap();
        assert_eq!(code, hermes_kcore::net::coap::Code(2, 4));
        assert_eq!(out[..length], data);
    }

    fn coap_retransmits_what_gets_lost() {
        // The peer pretends not to have heard the first of each message on this path.
        let mut client = coap::Client::new(service("coap")).unwrap();
        let mut out = [0; 64];
        let (code, length) = client.request(coap::GET, "/lossy", &[], &mut out, LONG).unwrap();
        assert_eq!(code, hermes_kcore::net::coap::Code(2, 5));
        assert_eq!(&out[..length], b"hello coap");
    }

    fn coap_takes_the_only_block_for_the_whole_answer() {
        let mut client = coap::Client::new(service("coap")).unwrap();
        let mut out = [0; 64];
        let (code, length) = client.request(coap::GET, "/one-block", &[], &mut out, LONG).unwrap();
        assert_eq!(code, coap::Code(2, 5));
        assert_eq!(&out[..length], b"hello coap");
    }

    fn coap_says_what_the_server_says() {
        let mut client = coap::Client::new(service("coap")).unwrap();
        let (code, _) = client.request(coap::GET, "/missing", &[], &mut [0; 8], LONG).unwrap();
        assert_eq!(code, hermes_kcore::net::coap::Code(4, 4));
    }

    fn an_http_get_comes_back() {
        let mut out = [0; 256];
        let response = http::request(service("http"), "GET", "peer.test", "/hello", &[], &mut out, LONG).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(&out[..response.length], b"hello from python\n");
    }

    fn a_chunked_http_response_comes_back_whole() {
        let mut out = [0; 256];
        let response = http::request(service("http"), "GET", "peer.test", "/chunked", &[], &mut out, LONG).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(&out[..response.length], b"first second third");
    }

    fn a_long_http_response_comes_back_whole() {
        let mut out = [0; 100_000];
        let response = http::request(service("http"), "GET", "peer.test", "/long", &[], &mut out, LONG).unwrap();
        assert_eq!(response.length, 100_000);
        let mut expected = [0; 1000];
        let mut source = Stream::new(77);
        for block in out.chunks(1000) {
            source.fill(&mut expected[..block.len()]);
            assert_eq!(*block, expected[..block.len()]);
        }
    }

    fn an_http_error_says_so_with_its_status() {
        let mut out = [0; 1024];
        let response = http::request(service("http"), "GET", "peer.test", "/missing", &[], &mut out, LONG).unwrap();
        assert_eq!(response.status, 404);
    }

    fn an_http_post_arrives() {
        let mut data = [0; 5000];
        Stream::new(13).fill(&mut data);
        let mut out = [0; 64];
        let response = http::request(service("http"), "POST", "peer.test", "/anything", &data, &mut out, LONG).unwrap();
        assert_eq!(response.status, 200);
        let mut expected = [0; 64];
        let expected = format_into(&mut expected, format_args!("got 5000 crc={:08x}", crc32_ieee_update(0, &data)));
        assert_eq!(&out[..response.length], expected.as_bytes());
    }

    fn a_response_too_long_for_the_buffer_is_an_error() {
        let mut out = [0; 10];
        assert_eq!(
            http::request(service("http"), "GET", "peer.test", "/long", &[], &mut out, LONG).err(),
            Some(http::ExchangeError::TooLong)
        );
    }

    fn python_is_happy_with_the_http_server() {
        let _ = interface();
        HTTP_SERVER.start();
        HTTP_READY.take(LONG).unwrap();
        let mut answer = [0; 32];
        let mut question = [0; 32];
        let text = format_into(&mut question, format_args!("http-in {HTTP_PORT}"));
        assert_eq!(ask(text, &mut answer), "ok");
        HTTP_DONE.take(LONG).unwrap();
    }

    fn a_file_comes_from_slirps_own_tftp_server() {
        let _ = interface();
        let mut source = Stream::new(3);
        let mut total = 0;
        tftp::get(
            SLIRP_TFTP,
            "from-slirp.bin",
            |block| {
                let mut expected = [0; 512];
                source.fill(&mut expected[..block.len()]);
                assert_eq!(*block, expected[..block.len()]);
                total += block.len();
            },
            LONG,
        )
        .unwrap();
        assert_eq!(total, 5000);
    }

    fn a_file_of_an_exact_number_of_blocks_comes_too() {
        let mut answer = [0; 16];
        assert_eq!(ask("tftp-put exact.bin 1024 8", &mut answer), "ok");
        let server = service("tftp");
        let mut total = 0;
        tftp::get(server, "exact.bin", |block| total += block.len(), LONG).unwrap();
        assert_eq!(total, 1024);
    }

    fn a_missing_file_says_so() {
        let result = tftp::get(service("tftp"), "no-such.bin", |_| {}, LONG);
        assert_eq!(result, Err(TransferError::Server(1)));
    }

    fn a_file_goes_to_the_host() {
        let mut contents = [0; 3000];
        Stream::new(5).fill(&mut contents);
        tftp::put(service("tftp"), "written.bin", &contents, LONG).unwrap();
        let mut answer = [0; 64];
        let mut expected = [0; 64];
        let expected = format_into(&mut expected, format_args!("3000 crc={:08x}", crc32_ieee_update(0, &contents)));
        assert_eq!(ask("tftp-written written.bin", &mut answer), expected);
    }

    fn a_websocket_echoes_and_answers_pings() {
        let mut socket = WebSocket::<4096>::connect(service("ws"), "peer.test", "/chat", LONG).unwrap();
        socket.send_text("hello", LONG).unwrap();
        let received = socket.receive(LONG).unwrap();
        assert!(received.text && received.last);
        assert_eq!(received.data, b"hello");
        let mut data = [0; 3000];
        Stream::new(17).fill(&mut data);
        socket.send_binary(&data, LONG).unwrap();
        let received = socket.receive(LONG).unwrap();
        assert!(!received.text);
        assert_eq!(received.data, data);
        socket.ping(b"are you there", LONG).unwrap();
        socket.send_text("after", LONG).unwrap();
        assert_eq!(socket.receive(LONG).unwrap().data, b"after");
        socket.close(LONG).unwrap();
    }

    fn a_websocket_the_server_closes_is_closed_once() {
        let mut socket = WebSocket::<512>::connect(service("ws"), "peer.test", "/parts", LONG).unwrap();
        // With a ping between the two.
        for (wanted, last) in [(&b"one "[..], false), (b"two", true), (b"three ", false)] {
            let received = socket.receive(LONG).unwrap();
            assert_eq!((received.data, received.text, received.last), (wanted, true, last));
        }
        // In the middle of a message. The peer sees that it's answered, and that nothing's said after that.
        for _ in 0..2 {
            assert_eq!(socket.receive(LONG).err(), Some(WebSocketError::Closed));
        }
        assert_eq!(socket.send_text("more", LONG), Err(WebSocketError::Closed));
        assert_eq!(socket.send_binary(b"more", LONG), Err(WebSocketError::Closed));
        assert_eq!(socket.ping(b"", LONG), Err(WebSocketError::Closed));
        assert_eq!(socket.close(LONG), Ok(()));
    }

    fn a_websocket_being_closed_still_answers_a_ping() {
        let socket = WebSocket::<512>::connect(service("ws"), "peer.test", "/late", LONG).unwrap();
        assert_eq!(socket.close(LONG), Ok(()));
    }

    fn a_websocket_with_nobody_upgrading_is_refused() {
        // Python's HTTP server has never heard of it, and gives it a 404.
        assert_eq!(
            WebSocket::<4096>::connect(service("http"), "peer.test", "/hello", LONG).err(),
            Some(WebSocketError::Refused)
        );
    }
}

hermes::ktest_main!("net_apps");
