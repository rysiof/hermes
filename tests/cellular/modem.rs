//! The whole of a cellular modem's path, against `tools/modem_peer/modem.py` on QEMU's second serial port: our
//! own modem simulator, written from 3GPP TS 27.007 and 27.010, with our own PPP peer behind its data call.
//! AT commands to learn what it is and to register, CMUX's channels, a PDP context, `ATD*99***1#`, PPP with
//! PAP, and then UDP and CoAP across it all to the far end. It's shut down and brought up again. The
//! simulator sends one CMUX frame with a bad FCS, which has to be dropped.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::modem::cellular::{self, Config, Info, Modem};
use hermes::net::Interface;
use hermes::net::ppp::Ipv4Link;
use hermes::sync::Locked;
use hermes::modem::cmux;
use hermes::net::coap;
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);
const PEER: Ipv4Addr = Ipv4Addr::new(10, 64, 0, 1);
const CONFIG: Config = Config {
    apn: hermes_config::MODEM_CELLULAR_APN,
    user: b"hermes",
    password: b"secret",
    registration_timeout_ms: 30_000,
};

static UP: Locked<Option<Modem>> = Locked::new(None);

/// The modem, brought up the first time and just looked at after: cases run in whatever order the linker
/// put them.
fn up() -> (Info, Ipv4Link, Interface) {
    let mut guard = UP.lock(Timeout::Forever).unwrap();
    let modem = match guard.take() {
        Some(modem) => modem,
        None => {
            let modem = cellular::bring_up(&CONFIG).unwrap();
            let info = modem.info;
            hermes::println!(
                "modem: {} {}, IMEI {}, IMSI {}, RSSI {}, registered {}",
                Info::text(info.manufacturer.as_bytes()),
                Info::text(info.model.as_bytes()),
                Info::text(info.imei.as_bytes()),
                Info::text(info.imsi.as_bytes()),
                info.rssi,
                info.registration
            );
            hermes::println!("ppp: {} from {}", modem.link.local, modem.link.peer);
            modem
        }
    };
    let found = (modem.info, modem.link, modem.interface);
    *guard = Some(modem);
    found
}

hermes::ktest! {
    fn the_modem_says_what_it_is_and_registers() {
        let (info, link, interface) = up();
        assert_eq!(info.manufacturer.as_bytes(), b"Hermes Modem Simulator");
        assert_eq!(info.model.as_bytes(), b"HMS-1");
        assert_eq!(info.imei.as_bytes(), b"490154203237518");
        assert_eq!(info.imsi.as_bytes(), b"001010123456789");
        assert_eq!((info.rssi, info.registration), (20, 1));
        assert_eq!(link.local, Ipv4Addr::new(10, 64, 0, 2));
        assert_eq!(interface.ipv4().unwrap().gateway, Some(PEER));
    }

    fn a_cmux_frame_with_a_bad_fcs_is_dropped() {
        up();
        let (bad, good) = cmux::fcs_stats();
        hermes::println!("cmux: {} good frames, {} bad FCS", good, bad);
        assert!(bad >= 1);
        assert!(good > 20);
    }

    fn udp_and_coap_across_the_modem() {
        up();
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap();
        let echo = SocketAddr::new(IpAddr::V4(PEER), 7);
        let mut message = [0u8; 600];
        for (i, b) in message.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        socket.send_to(&message, echo, LONG).unwrap();
        let mut back = [0u8; 1500];
        let (length, from) = socket.recv_from(&mut back, LONG).unwrap();
        assert_eq!((from, &back[..length]), (echo, &message[..]));
        let mut client = coap::Client::new(SocketAddr::new(IpAddr::V4(PEER), 5683)).unwrap();
        let mut out = [0u8; 64];
        let (code, length) = client.request(coap::GET, "/hello", &[], &mut out, LONG).unwrap();
        assert_eq!(code, hermes_kcore::net::coap::Code(2, 5));
        assert_eq!(&out[..length], b"hello from the network");
    }

    fn shut_down_and_up_again() {
        up();
        let mut guard = UP.lock(Timeout::Forever).unwrap();
        cellular::shut_down().unwrap();
        assert_eq!(hermes::net::ppp::phase().0, hermes::net::ppp::Phase::Dead);
        let modem = cellular::bring_up(&CONFIG).unwrap();
        assert_eq!(modem.link.local, Ipv4Addr::new(10, 64, 0, 2));
        *guard = Some(modem);
    }
}

hermes::ktest_main!("cellular_modem");
