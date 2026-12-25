//! `hermes::net::mqtt` against amqtt's broker, and another client of it: `tools/net_peer/mqtt_stranger.py`, on a tap
//! device in a namespace of the run's own.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::mqtt::{Client, ClientError, Qos};

include!("stranger_common.rs");

const BROKER: SocketAddr = SocketAddr::new(PEER, 1883);

/// What's kept for whoever subscribes to it.
const KEPT: &[u8] = b"linux/kept";

/// What comes next, which has to be this. amqtt 0.12.2 gives whoever connects what's kept for any subscription it has
/// ever had, before they've asked for anything, so that's passed over where it isn't what's wanted.
fn expect<const N: usize>(client: &mut Client<N>, topic: &[u8], payload: &[u8]) {
    loop {
        let message = client.receive(LONG).unwrap().expect("nothing came");
        if message.topic == KEPT && topic != KEPT {
            continue;
        }
        assert_eq!(core::str::from_utf8(message.topic), core::str::from_utf8(topic));
        assert!(
            message.payload == payload,
            "another payload, of {}",
            message.payload.len()
        );
        return;
    }
}

hermes::ktest! {
    fn a_broker_that_wants_a_password_refuses() {
        start();
        let refused = Client::<256>::connect(SocketAddr::new(PEER, 1884), b"image", 60, LONG).err();
        // Not authorized: 3.2.2.3.
        assert_eq!(refused, Some(ClientError::Refused(5)));
        ended(5);
    }

    fn a_message_kept_from_before_comes_with_the_subscription() {
        start();
        let mut client = Client::<256>::connect(BROKER, b"image-kept", 60, LONG).unwrap();
        client.subscribe(KEPT, Qos::AtLeastOnce, LONG).unwrap();
        expect(&mut client, KEPT, b"from before");
        client.disconnect(LONG).unwrap();
        ended(5);
    }

    fn messages_go_to_another_client_and_come_back() {
        start();
        let mut client = Client::<4096>::connect(BROKER, b"image-echo", 60, LONG).unwrap();
        client.subscribe(b"linux/+", Qos::AtLeastOnce, LONG).unwrap();
        // The one that's kept for everybody.
        expect(&mut client, KEPT, b"from before");
        client.publish(b"image/echo", b"stressed", Qos::AtMostOnce, LONG).unwrap();
        expect(&mut client, b"linux/echo", b"desserts");
        client.publish(b"image/echo", b"stressed", Qos::AtLeastOnce, LONG).unwrap();
        expect(&mut client, b"linux/echo", b"desserts");
        client.publish(b"image/echo", b"", Qos::AtLeastOnce, LONG).unwrap();
        expect(&mut client, b"linux/echo", b"");
        let mut long: alloc::vec::Vec<u8> = (0..3000u32).map(|at| (at * 7 / 3) as u8).collect();
        client.publish(b"image/echo", &long, Qos::AtLeastOnce, LONG).unwrap();
        long.reverse();
        expect(&mut client, b"linux/echo", &long);
        client.publish(b"image/twice", b"sent at QoS 2", Qos::AtMostOnce, LONG).unwrap();
        expect(&mut client, b"linux/echo", b"sent at QoS 2");
        client.unsubscribe(b"linux/+", LONG).unwrap();
        client.publish(b"image/twice", b"to nobody", Qos::AtLeastOnce, LONG).unwrap();
        assert_eq!(client.receive(Timeout::from_millis(1000)), Ok(None));
        client.disconnect(LONG).unwrap();
        ended(5);
    }

    // At least once is the broker's promise until it's told that a message has come. What comes while this end
    // waits to hear of its own has come.
    fn messages_that_come_while_one_is_being_sent_are_not_lost() {
        start();
        let mut client = Client::<4096>::connect(BROKER, b"image-many", 60, LONG).unwrap();
        client.subscribe(b"linux/many", Qos::AtLeastOnce, LONG).unwrap();
        client.publish(b"image/many", b"please", Qos::AtLeastOnce, LONG).unwrap();
        for number in 0..20 {
            client.publish(b"image/note", alloc::format!("{number}").as_bytes(), Qos::AtLeastOnce, LONG).unwrap();
            hermes::thread::sleep(20);
        }
        for number in 0..10 {
            expect(&mut client, b"linux/many", alloc::format!("{number}").as_bytes());
        }
        assert_eq!(client.missed(), 0);
        client.disconnect(LONG).unwrap();
        ended(5);
    }

    fn a_connection_with_nothing_to_say_is_kept() {
        start();
        // amqtt gives up after one and a half times this.
        let mut client = Client::<256>::connect(BROKER, b"image-quiet", 2, LONG).unwrap();
        while let Some(message) = client.receive(Timeout::from_millis(8000)).unwrap() {
            assert_eq!(message.topic, KEPT);
        }
        client.publish(b"image/quiet", b"still here", Qos::AtLeastOnce, LONG).unwrap();
        client.disconnect(LONG).unwrap();
        ended(5);
    }
}

hermes::ktest_main!("net_mqtt_stranger");
