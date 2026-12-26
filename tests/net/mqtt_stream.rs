//! `hermes::net::mqtt` over a stream of the test's own, which says what a broker would, and stops taking bytes where it's
//! told to: what a network does only now and then, each time.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::cell::RefCell;
use hermes::net::mqtt::{Client, ClientError, Qos};
use hermes::net::socket::SocketError;
use hermes::net::stream::ByteStream;
use hermes::time::Timeout;

const SOON: Timeout = Timeout::from_millis(50);
const CONNACK: [u8; 4] = [0x20, 2, 0, 0];

/// The broker's end.
#[derive(Default)]
struct Broker {
    /// What it's said that hasn't been read yet.
    says: Vec<u8>,
    /// What it's been sent.
    heard: Vec<u8>,
    /// How much more it takes, if there's an end to that.
    room: Option<usize>,
}

struct Wire<'a>(&'a RefCell<Broker>);

impl ByteStream for Wire<'_> {
    type Error = SocketError;

    fn read(&mut self, out: &mut [u8], timeout: Timeout) -> Result<usize, SocketError> {
        let mut broker = self.0.borrow_mut();
        let count = out.len().min(broker.says.len());
        if count == 0 {
            return Err(ran_out(timeout));
        }
        out[..count].copy_from_slice(&broker.says[..count]);
        broker.says.drain(..count);
        Ok(count)
    }

    fn write(&mut self, data: &[u8], timeout: Timeout) -> Result<usize, SocketError> {
        let mut broker = self.0.borrow_mut();
        let count = data.len().min(broker.room.unwrap_or(usize::MAX));
        if count == 0 {
            return Err(ran_out(timeout));
        }
        broker.heard.extend_from_slice(&data[..count]);
        broker.room = broker.room.map(|room| room - count);
        Ok(count)
    }

    fn write_all(&mut self, mut data: &[u8], timeout: Timeout) -> Result<(), SocketError> {
        while !data.is_empty() {
            let count = self.write(data, timeout)?;
            data = &data[count..];
        }
        Ok(())
    }

    fn shutdown(&mut self, _timeout: Timeout) -> Result<(), SocketError> {
        Ok(())
    }

    fn is_would_block(error: SocketError) -> bool {
        error == SocketError::WouldBlock
    }
}

/// Time running out, once some has gone by.
fn ran_out(timeout: Timeout) -> SocketError {
    if timeout == Timeout::NoWait {
        return SocketError::WouldBlock;
    }
    hermes::thread::sleep(10);
    SocketError::TimedOut
}

/// A message on `t` at QoS 1: 16 bytes, with the ID it's sent under in its payload too.
fn message(id: u8) -> [u8; 16] {
    let mut bytes = *b"\x32\x0e\x00\x01t\x00?message ?";
    (bytes[6], bytes[15]) = (id, id);
    bytes
}

fn puback(id: u8) -> [u8; 4] {
    [0x40, 2, 0, id]
}

fn connect<const N: usize>(broker: &RefCell<Broker>) -> Client<N, Wire<'_>> {
    broker.borrow_mut().says.extend_from_slice(&CONNACK);
    let client = Client::connect_over(Wire(broker), b"id", 0, SOON).unwrap();
    broker.borrow_mut().heard.clear();
    client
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
        // Not before the first's acknowledgment has gone.
        assert_eq!(next(&mut client), None);
        broker.borrow_mut().room = None;
        assert_eq!(next(&mut client), Some(2));
        assert_eq!(broker.borrow().heard, [puback(1), puback(2)].concat(), "finished, not begun again");
    }

    fn what_comes_after_a_packet_cut_short_comes_after_all_of_it() {
        let broker = RefCell::default();
        let mut client = connect::<64>(&broker);
        broker.borrow_mut().room = Some(4);
        let timed_out = Err(ClientError::Socket(SocketError::TimedOut));
        assert_eq!(client.publish(b"cut", b"short", Qos::AtMostOnce, SOON), timed_out);
        broker.borrow_mut().room = None;
        client.publish(b"o", b"whole", Qos::AtMostOnce, SOON).unwrap();
        assert_eq!(broker.borrow().heard, b"\x30\x0a\x00\x03cutshort\x30\x08\x00\x01owhole");
    }
}

hermes::ktest_main!("net_mqtt_stream");
