//! `hermes::net::mqtt` over a stream of the test's own, which says what a broker would, and stops taking bytes where it's
//! told to.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::mqtt::{Client, ClientError, Qos};

include!("wire.rs");

const CONNACK: [u8; 4] = [0x20, 2, 0, 0];

/// A message on `t` at QoS 1: 16 bytes, with the ID it's sent under in its payload too.
fn message(id: u8) -> [u8; 16] {
    let mut bytes = *b"\x32\x0e\x00\x01t\x00?message ?";
    (bytes[6], bytes[15]) = (id, id);
    bytes
}

fn puback(id: u8) -> [u8; 4] {
    [0x40, 2, 0, id]
}

fn connect<const N: usize>(broker: &RefCell<Peer>) -> Client<N, Wire<'_>> {
    broker.borrow_mut().says.extend_from_slice(&CONNACK);
    let client = Client::connect_over(Wire(broker), b"id", 0, SOON).unwrap();
    broker.borrow_mut().heard.clear();
    client
}

/// Publishes 12 bytes that there isn't the room for.
fn cut_short<const N: usize>(client: &mut Client<N, Wire<'_>>) {
    let error = client.publish(b"cut", b"short", Qos::AtMostOnce, SOON).unwrap_err();
    // After a pause of the host's there may be no time left to wait for, which is `WouldBlock`.
    assert!(
        matches!(
            error,
            ClientError::Socket(SocketError::TimedOut | SocketError::WouldBlock)
        ),
        "{error:?}"
    );
}

/// The ID in the payload of what comes next.
fn next<const N: usize>(client: &mut Client<N, Wire<'_>>) -> Option<u8> {
    client.receive(SOON).unwrap().map(|message| {
        assert_eq!(message.topic, b"t");
        assert_eq!(message.payload[..8], *b"message ");
        message.payload[8]
    })
}

hermes::ktest! {
    fn what_there_was_no_room_for_is_counted_and_not_acknowledged() {
        let broker = RefCell::default();
        // Room for four.
        let mut client = connect::<64>(&broker);
        for id in 1..=6 {
            broker.borrow_mut().says.extend_from_slice(&message(id));
        }
        // To the client's own, whose ID is its first.
        broker.borrow_mut().says.extend_from_slice(&puback(1));
        client.publish(b"o", b"", Qos::AtLeastOnce, SOON).unwrap();
        assert_eq!(broker.borrow().heard, b"\x32\x05\x00\x01o\x00\x01", "and nothing's been acknowledged yet");
        broker.borrow_mut().heard.clear();
        // The fifth, the sixth and the acknowledgment each needed the room of one.
        assert_eq!(client.missed(), 3);
        for id in 4..=6 {
            assert_eq!(next(&mut client), Some(id));
            assert_eq!(core::mem::take(&mut broker.borrow_mut().heard), puback(id));
        }
        assert_eq!(next(&mut client), None);
        // One that comes with room to spare is one more, and the count is of what's gone.
        broker.borrow_mut().says.extend_from_slice(&message(7));
        assert_eq!(next(&mut client), Some(7));
        assert_eq!(client.missed(), 3);
    }

    fn a_message_whose_acknowledgment_is_cut_short_is_not_lost() {
        let broker = RefCell::default();
        let mut client = connect::<64>(&broker);
        broker.borrow_mut().says.extend_from_slice(&message(1));
        broker.borrow_mut().says.extend_from_slice(&message(2));
        broker.borrow_mut().room = Some(2);
        assert_eq!(next(&mut client), Some(1), "time running out on its acknowledgment lost it");
        assert_eq!(broker.borrow().heard, puback(1)[..2]);
        assert_eq!(next(&mut client), Some(2), "what's come waits for what's still to go");
        assert_eq!(broker.borrow().heard, puback(1)[..2]);
        broker.borrow_mut().room = None;
        assert_eq!(next(&mut client), None);
        assert_eq!(broker.borrow().heard, [puback(1), puback(2)].concat(), "finished, not begun again");
    }

    fn a_message_there_is_no_room_to_acknowledge_waits_for_it() {
        let broker = RefCell::default();
        let mut client = connect::<64>(&broker);
        for id in 1..=20 {
            broker.borrow_mut().says.extend_from_slice(&message(id));
        }
        broker.borrow_mut().room = Some(0);
        // Room for as many acknowledgments in what's to go.
        for id in 1..=16 {
            assert_eq!(next(&mut client), Some(id));
        }
        assert_eq!(next(&mut client), None);
        assert_eq!(next(&mut client), None);
        broker.borrow_mut().room = None;
        for id in 17..=20 {
            assert_eq!(next(&mut client), Some(id));
        }
        assert_eq!(next(&mut client), None);
        let all: Vec<u8> = (1..=20).flat_map(puback).collect();
        assert_eq!(broker.borrow().heard, all, "each once, and in order");
    }

    fn what_has_come_is_had_while_a_packet_is_cut_short() {
        let broker = RefCell::default();
        let mut client = connect::<64>(&broker);
        broker.borrow_mut().room = Some(4);
        cut_short(&mut client);
        // Which it may want read before it takes any more.
        broker.borrow_mut().says.extend_from_slice(&message(1));
        assert_eq!(next(&mut client), Some(1));
        broker.borrow_mut().room = None;
        assert_eq!(next(&mut client), None);
        assert_eq!(broker.borrow().heard, [&b"\x30\x0a\x00\x03cutshort"[..], &puback(1)].concat());
    }

    fn what_comes_after_a_packet_cut_short_comes_after_all_of_it() {
        let broker = RefCell::default();
        let mut client = connect::<64>(&broker);
        broker.borrow_mut().room = Some(4);
        cut_short(&mut client);
        broker.borrow_mut().room = None;
        client.publish(b"o", b"whole", Qos::AtMostOnce, SOON).unwrap();
        assert_eq!(broker.borrow().heard, b"\x30\x0a\x00\x03cutshort\x30\x08\x00\x01owhole");
    }
}

hermes::ktest_main!("net_mqtt_stream");
