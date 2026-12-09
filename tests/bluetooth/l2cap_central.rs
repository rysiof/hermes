//! A central that opens an L2CAP credit-based channel to PSM 0x29 on an echo server, Zephyr's own host and
//! controller (third_party/zephyr_ble/l2cap_echo) or Hermes's (`l2cap_peripheral.rs`), sends it SDUs from 0 bytes to
//! the 256 both ends take, segmented to the server's MPS and sent on its credits, and has each back, segmented to this
//! end's 64-byte MPS and put back together here. Then it closes the channel, and the link. See docs/DESIGN.md §7.73.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, ConnParams, Error, Event, Service, gap, l2cap};
use hermes::println;

static NONE: [Service; 0] = [];
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};
const PSM: u16 = 0x29;
/// Each length below the MPS, at it and either side of where a K-frame's room runs out, and the MTU.
const LENGTHS: [usize; 10] = [0, 1, 23, 61, 62, 63, 64, 65, 200, l2cap::MTU];

fn connect() -> bluetooth::Conn {
    bluetooth::scan(true, 60, 30, true).unwrap();
    let peer = loop {
        match bluetooth::next_event(10_000) {
            Some(Event::AdvReport {
                kind: 0x00,
                address,
                data,
                ..
            }) if gap::name(data.as_slice()).is_some_and(|n| n.ends_with(b"L2CAP echo")) => break address,
            Some(_) => {}
            None => panic!("no echo server"),
        }
    };
    bluetooth::stop_scan().unwrap();
    bluetooth::connect(peer, PARAMS).unwrap();
    let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(10_000, |e| matches!(e, Event::Connected { .. }))
    else {
        panic!("not connected");
    };
    conn
}

hermes::ktest! {
    fn opens_a_channel_and_has_every_sdu_echoed() {
        bluetooth::enable(&NONE).unwrap();
        let conn = connect();
        let (chan, peer_mtu) = l2cap::connect(conn, PSM, 5_000).unwrap();
        let info = l2cap::info(chan).unwrap();
        println!("channel {:#x} open: peer MTU {} MPS {}, {} credits", chan, peer_mtu, info.peer_mps, info.tx_credits);
        // Zephyr's server takes 512, Hermes's 256: this end sends 256 at most either way.
        assert!(peer_mtu as usize >= l2cap::MTU);
        let mut sdu = [0u8; l2cap::MTU];
        let mut back = [0u8; l2cap::MTU];
        for len in LENGTHS {
            for (i, b) in sdu[..len].iter_mut().enumerate() {
                *b = (i * 7 + len) as u8;
            }
            l2cap::send(chan, &sdu[..len]).unwrap();
            if len == 200 {
                // A wait for something else drops the echo's event: the SDU's still there, and taken without it.
                let _ = bluetooth::wait_for(2_000, |_| false);
                assert_eq!(l2cap::pending(chan), Some(len));
            } else {
                let Some(Event::ChannelReceived { len: got, .. }) =
                    bluetooth::wait_for(10_000, |e| matches!(e, Event::ChannelReceived { chan: c, .. } if *c == chan))
                else {
                    panic!("no echo of {}", len);
                };
                assert_eq!(usize::from(got), len);
            }
            assert_eq!(l2cap::recv(chan, &mut back), Some(len));
            assert_eq!(&back[..len], &sdu[..len]);
            let sum: u32 = sdu[..len].iter().map(|&b| u32::from(b)).sum();
            println!("echoed {} bytes, sum {}", len, sum);
        }
        // Longer than this end sends isn't sent, though Zephyr's server would take it: a size error, not Busy.
        assert_eq!(l2cap::send(chan, &[0; l2cap::MTU + 1]), Err(Error::NotSupported));
        l2cap::disconnect(chan).unwrap();
        assert_eq!(
            bluetooth::wait_for(5_000, |e| matches!(e, Event::ChannelDisconnected { .. })),
            Some(Event::ChannelDisconnected { conn, chan })
        );
        println!("channel closed");
        bluetooth::disconnect(conn, 0x13).unwrap();
        assert_eq!(
            bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. })),
            Some(Event::Disconnected { conn, reason: 0x16 })
        );
    }
}

hermes::ktest_main!("l2cap_central");
