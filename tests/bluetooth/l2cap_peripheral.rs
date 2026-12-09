//! An L2CAP echo server: a peripheral that takes credit-based channels to PSM 0x29 and sends each SDU back. Its
//! client is Hermes's `l2cap_central.rs`, which closes the channel when it's done, or Zephyr's own
//! `samples/bluetooth/l2cap_coc_initiator`, which opens the channel and greets it every two seconds forever: after
//! three of its greetings this end closes the channel, and then the link. See docs/DESIGN.md §7.73.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Error, Event, Service, gap, l2cap};
use hermes::println;

static NONE: [Service; 0] = [];
const PSM: u16 = 0x29;
const GREETING: &[u8] = b"Hello from client";

hermes::ktest! {
    fn accepts_a_channel_and_echoes_what_comes() {
        bluetooth::enable(&NONE).unwrap();
        l2cap::listen(PSM).unwrap();
        let mut data = gap::AdData::new();
        gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
        gap::push(&mut data, gap::ad::NAME_COMPLETE, b"Hermes L2CAP echo");
        bluetooth::advertise(100, true, data.as_slice(), &[]).unwrap();
        let Some(Event::Connected { conn, .. }) = bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. }))
        else {
            panic!("not connected");
        };
        let Some(Event::ChannelConnected { chan, peer_mtu, .. }) =
            bluetooth::wait_for(10_000, |e| matches!(e, Event::ChannelConnected { .. }))
        else {
            panic!("no channel");
        };
        let info = l2cap::info(chan).unwrap();
        println!("channel {:#x} accepted: peer MTU {} MPS {}, {} credits", chan, peer_mtu, info.peer_mps, info.tx_credits);
        let mut sdu = [0u8; l2cap::MTU];
        let mut greetings = 0;
        let mut echoed = 0;
        loop {
            match bluetooth::next_event(10_000) {
                Some(Event::ChannelReceived { chan: c, .. }) if c == chan => {
                    let len = l2cap::recv(chan, &mut sdu).unwrap();
                    let sum: u32 = sdu[..len].iter().map(|&b| u32::from(b)).sum();
                    println!("received {} bytes, sum {}", len, sum);
                    // The last echo may still be going, on the peer's credits.
                    while l2cap::send(chan, &sdu[..len]) == Err(Error::Busy) {
                        hermes::time::sleep(10);
                    }
                    echoed += 1;
                    if &sdu[..len] == GREETING {
                        greetings += 1;
                        if greetings == 3 {
                            hermes::time::sleep(500);
                            l2cap::disconnect(chan).unwrap();
                        }
                    }
                }
                Some(Event::ChannelDisconnected { chan: c, .. }) if c == chan => break,
                Some(_) => {}
                None => panic!("the channel went quiet"),
            }
        }
        println!("channel closed after {} echoes", echoed);
        assert!(echoed >= 3);
        match bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. })) {
            // Hermes's central disconnects.
            Some(Event::Disconnected { .. }) => {}
            // Zephyr's initiator doesn't.
            _ => {
                bluetooth::disconnect(conn, 0x13).unwrap();
                assert!(bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. })).is_some());
            }
        }
    }
}

hermes::ktest_main!("l2cap_peripheral");
