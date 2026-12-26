//! MQTT 3.1.1's packets, after Zephyr's `net/lib/mqtt`: written to and read from bytes, with nothing here
//! knowing about a connection. QoS 2 and MQTT 5 aren't here.

/// A packet's type, from its first byte.
const CONNECT: u8 = 1;
const CONNACK: u8 = 2;
const PUBLISH: u8 = 3;
const PUBACK: u8 = 4;
const SUBSCRIBE: u8 = 8;
const SUBACK: u8 = 9;
const UNSUBSCRIBE: u8 = 10;
const UNSUBACK: u8 = 11;
const PINGREQ: u8 = 12;
const PINGRESP: u8 = 13;
const DISCONNECT: u8 = 14;

/// The most the protocol's length field can say.
const MAX_REMAINING: usize = 268_435_455;

/// What's wrong with a packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MqttError {
    /// It won't fit in the buffer it's being written to, or a string's too long for the protocol.
    TooLong,
    /// It's not what the protocol says it should be.
    Malformed,
}

/// How hard to try with a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Qos {
    AtMostOnce = 0,
    AtLeastOnce = 1,
}

/// A packet from a broker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Packet<'a> {
    ConnAck {
        session_present: bool,
        code: u8,
    },
    Publish {
        topic: &'a [u8],
        payload: &'a [u8],
        packet_id: Option<u16>,
        retain: bool,
    },
    PubAck {
        packet_id: u16,
    },
    SubAck {
        packet_id: u16,
        codes: &'a [u8],
    },
    UnsubAck {
        packet_id: u16,
    },
    PingResp,
}

struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn bytes(&mut self, data: &[u8]) -> Result<(), MqttError> {
        let end = self.at.checked_add(data.len()).ok_or(MqttError::TooLong)?;
        self.out
            .get_mut(self.at..end)
            .ok_or(MqttError::TooLong)?
            .copy_from_slice(data);
        self.at = end;
        Ok(())
    }

    fn string(&mut self, text: &[u8]) -> Result<(), MqttError> {
        let length = u16::try_from(text.len()).map_err(|_| MqttError::TooLong)?;
        self.bytes(&length.to_be_bytes())?;
        self.bytes(text)
    }

    /// Starts a packet whose body comes to `remaining` bytes.
    fn header(&mut self, first: u8, remaining: usize) -> Result<(), MqttError> {
        if remaining > MAX_REMAINING {
            return Err(MqttError::TooLong);
        }
        self.bytes(&[first])?;
        let mut left = remaining;
        loop {
            let byte = (left % 128) as u8;
            left /= 128;
            self.bytes(&[if left > 0 { byte | 0x80 } else { byte }])?;
            if left == 0 {
                return Ok(());
            }
        }
    }
}

/// Writes a CONNECT, always asking for a clean session. Says how long it is.
pub fn encode_connect(out: &mut [u8], client_id: &[u8], keep_alive: u16) -> Result<usize, MqttError> {
    let mut writer = Writer { out, at: 0 };
    writer.header(CONNECT << 4, 10 + 2 + client_id.len())?;
    writer.string(b"MQTT")?;
    writer.bytes(&[4, 0x02])?;
    writer.bytes(&keep_alive.to_be_bytes())?;
    writer.string(client_id)?;
    Ok(writer.at)
}

/// Writes a PUBLISH. At least once, it takes an ID.
pub fn encode_publish(
    out: &mut [u8],
    topic: &[u8],
    payload: &[u8],
    qos: Qos,
    packet_id: u16,
) -> Result<usize, MqttError> {
    if topic.is_empty() || topic.iter().any(|byte| matches!(byte, b'+' | b'#' | 0)) {
        return Err(MqttError::Malformed);
    }
    let id_length = if qos == Qos::AtMostOnce { 0 } else { 2 };
    let mut writer = Writer { out, at: 0 };
    writer.header(
        (PUBLISH << 4) | ((qos as u8) << 1),
        2 + topic.len() + id_length + payload.len(),
    )?;
    writer.string(topic)?;
    if qos != Qos::AtMostOnce {
        writer.bytes(&packet_id.to_be_bytes())?;
    }
    writer.bytes(payload)?;
    Ok(writer.at)
}

/// Writes a SUBSCRIBE for one topic filter.
pub fn encode_subscribe(out: &mut [u8], topic: &[u8], qos: Qos, packet_id: u16) -> Result<usize, MqttError> {
    let mut writer = Writer { out, at: 0 };
    writer.header((SUBSCRIBE << 4) | 2, 2 + 2 + topic.len() + 1)?;
    writer.bytes(&packet_id.to_be_bytes())?;
    writer.string(topic)?;
    writer.bytes(&[qos as u8])?;
    Ok(writer.at)
}

/// Writes an UNSUBSCRIBE for one topic filter.
pub fn encode_unsubscribe(out: &mut [u8], topic: &[u8], packet_id: u16) -> Result<usize, MqttError> {
    let mut writer = Writer { out, at: 0 };
    writer.header((UNSUBSCRIBE << 4) | 2, 2 + 2 + topic.len())?;
    writer.bytes(&packet_id.to_be_bytes())?;
    writer.string(topic)?;
    Ok(writer.at)
}

/// Writes the acknowledgment of a message that came at least once.
pub fn encode_puback(out: &mut [u8; 4], packet_id: u16) {
    out[0] = PUBACK << 4;
    out[1] = 2;
    out[2..4].copy_from_slice(&packet_id.to_be_bytes());
}

pub const PINGREQ_PACKET: [u8; 2] = [PINGREQ << 4, 0];
pub const DISCONNECT_PACKET: [u8; 2] = [DISCONNECT << 4, 0];

fn id_of(body: &[u8]) -> Result<u16, MqttError> {
    let bytes: [u8; 2] = body.try_into().map_err(|_| MqttError::Malformed)?;
    Ok(u16::from_be_bytes(bytes))
}

/// Reads a packet from the start of what's arrived so far. `Ok(None)` if that isn't all of it, and otherwise
/// what it is and how long. What's too long for this end's buffer, it can never read, and it's for
/// whoever's calling to see that the buffer's full.
pub fn decode(data: &[u8]) -> Result<Option<(Packet<'_>, usize)>, MqttError> {
    let Some(&first) = data.first() else {
        return Ok(None);
    };
    let mut remaining = 0usize;
    let mut at = 1;
    loop {
        if at > 4 {
            return Err(MqttError::Malformed);
        }
        let Some(&byte) = data.get(at) else {
            return Ok(None);
        };
        remaining |= usize::from(byte & 0x7f) << (7 * (at - 1));
        at += 1;
        if byte & 0x80 == 0 {
            break;
        }
    }
    let total = at + remaining;
    let Some(body) = data.get(at..total) else {
        return Ok(None);
    };
    let flags = first & 0xf;
    let packet = match first >> 4 {
        CONNACK if flags == 0 => {
            let [session, code] = *body else {
                return Err(MqttError::Malformed);
            };
            if session > 1 {
                return Err(MqttError::Malformed);
            }
            Packet::ConnAck {
                session_present: session == 1,
                code,
            }
        }
        PUBLISH => {
            let qos = (flags >> 1) & 3;
            // At QoS 2 there'd be more to say back than an acknowledgment, and nobody here asks for it.
            if qos > 1 || (qos == 0 && flags & 8 != 0) {
                return Err(MqttError::Malformed);
            }
            let bytes = body.first_chunk::<2>().ok_or(MqttError::Malformed)?;
            let topic_end = 2 + usize::from(u16::from_be_bytes(*bytes));
            let topic = body.get(2..topic_end).ok_or(MqttError::Malformed)?;
            let (packet_id, payload_at) = if qos == 0 {
                (None, topic_end)
            } else {
                let id = id_of(body.get(topic_end..topic_end + 2).ok_or(MqttError::Malformed)?)?;
                if id == 0 {
                    return Err(MqttError::Malformed);
                }
                (Some(id), topic_end + 2)
            };
            Packet::Publish {
                topic,
                payload: &body[payload_at..],
                packet_id,
                retain: flags & 1 != 0,
            }
        }
        PUBACK if flags == 0 => Packet::PubAck {
            packet_id: id_of(body)?,
        },
        SUBACK if flags == 0 => {
            if body.len() < 3 {
                return Err(MqttError::Malformed);
            }
            Packet::SubAck {
                packet_id: id_of(&body[..2])?,
                codes: &body[2..],
            }
        }
        UNSUBACK if flags == 0 => Packet::UnsubAck {
            packet_id: id_of(body)?,
        },
        PINGRESP if flags == 0 && body.is_empty() => Packet::PingResp,
        _ => return Err(MqttError::Malformed),
    };
    Ok(Some((packet, total)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;

    #[test]
    fn a_connect_is_as_the_standard_has_it() {
        let mut out = [0; 64];
        let length = encode_connect(&mut out, b"me", 60).unwrap();
        assert_eq!(out[..length], *b"\x10\x0e\x00\x04MQTT\x04\x02\x00\x3c\x00\x02me");
    }

    #[test]
    fn publishing_is_as_the_standard_has_it() {
        let mut out = [0; 64];
        let length = encode_publish(&mut out, b"a/b", b"hi", Qos::AtMostOnce, 0).unwrap();
        assert_eq!(out[..length], *b"\x30\x07\x00\x03a/bhi");
        let length = encode_publish(&mut out, b"a/b", b"hi", Qos::AtLeastOnce, 5).unwrap();
        assert_eq!(out[..length], *b"\x32\x09\x00\x03a/b\x00\x05hi");
    }

    #[test]
    fn topics_with_wildcards_cant_be_published_to() {
        let mut out = [0; 64];
        for topic in [&b"a/+"[..], b"#", b"", b"a\0b"] {
            assert_eq!(
                encode_publish(&mut out, topic, b"", Qos::AtMostOnce, 0),
                Err(MqttError::Malformed)
            );
        }
    }

    #[test]
    fn subscribing_is_as_the_standard_has_it() {
        let mut out = [0; 64];
        let length = encode_subscribe(&mut out, b"t", Qos::AtLeastOnce, 9).unwrap();
        assert_eq!(out[..length], *b"\x82\x06\x00\x09\x00\x01t\x01");
        let length = encode_unsubscribe(&mut out, b"t", 9).unwrap();
        assert_eq!(out[..length], *b"\xa2\x05\x00\x09\x00\x01t");
    }

    #[test]
    fn long_lengths_take_more_bytes() {
        let mut out = vec![0; 20_000];
        let payload = vec![7; 16_000];
        let length = encode_publish(&mut out, b"t", &payload, Qos::AtMostOnce, 0).unwrap();
        assert_eq!(out[1..3], [0x83, 0x7d], "{:x?}", &out[..4]);
        let (packet, consumed) = decode(&out[..length]).unwrap().unwrap();
        assert_eq!(consumed, length);
        let Packet::Publish {
            topic, payload: got, ..
        } = packet
        else {
            panic!();
        };
        assert_eq!(topic, b"t");
        assert_eq!(got, &payload[..]);
    }

    #[test]
    fn a_buffer_too_small_says_so() {
        let mut out = [0; 8];
        assert_eq!(
            encode_publish(&mut out, b"topic", b"payload", Qos::AtMostOnce, 0),
            Err(MqttError::TooLong)
        );
        assert_eq!(encode_connect(&mut out, b"", 0), Err(MqttError::TooLong));
    }

    #[test]
    fn packets_are_read_as_they_are() {
        assert_eq!(
            decode(b"\x20\x02\x01\x05").unwrap().unwrap(),
            (
                Packet::ConnAck {
                    session_present: true,
                    code: 5
                },
                4
            )
        );
        assert_eq!(
            decode(b"\x40\x02\x01\x02").unwrap().unwrap(),
            (Packet::PubAck { packet_id: 258 }, 4)
        );
        assert_eq!(
            decode(b"\x90\x03\x00\x09\x80").unwrap().unwrap(),
            (
                Packet::SubAck {
                    packet_id: 9,
                    codes: &[0x80]
                },
                5
            )
        );
        assert_eq!(
            decode(b"\xb0\x02\x00\x09").unwrap().unwrap(),
            (Packet::UnsubAck { packet_id: 9 }, 4)
        );
        assert_eq!(decode(b"\xd0\x00").unwrap().unwrap(), (Packet::PingResp, 2));
        assert_eq!(
            decode(b"\x33\x08\x00\x01t\x00\x07abc").unwrap().unwrap(),
            (
                Packet::Publish {
                    topic: b"t",
                    payload: b"abc",
                    packet_id: Some(7),
                    retain: true
                },
                10
            )
        );
    }

    #[test]
    fn a_partial_packet_needs_more() {
        let whole = b"\x33\x08\x00\x01t\x00\x07abc";
        for length in 0..whole.len() {
            assert_eq!(decode(&whole[..length]), Ok(None), "{length}");
        }
        assert_eq!(decode(&[0x30, 0x80]), Ok(None));
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in [
            &b"\x20\x03\x00\x00\x00"[..], // A CONNACK too long.
            b"\x20\x02\x02\x00",          // With a flag that's not there.
            b"\x21\x02\x00\x00",          // With its reserved bits set.
            b"\x36\x03\x00\x00\x00",      // QoS 3.
            b"\x34\x05\x00\x01t\x00\x01", // QoS 2, which was never asked for.
            b"\x38\x03\x00\x01t",         // DUP at QoS 0.
            b"\x30\x03\x00\x09t",         // A topic past the end.
            b"\x32\x05\x00\x01t\x00\x00", // An ID of zero.
            b"\x32\x04\x00\x01t\x00",     // Half an ID.
            b"\x40\x03\x00\x01\x02",      // A PUBACK too long.
            b"\x90\x02\x00\x01",          // A SUBACK with no codes.
            b"\xd0\x01\x00",              // A PINGRESP with something in it.
            b"\x10\x00",                  // What only clients send.
            b"\xf0\x00",                  // What nobody does.
            b"\x30\x80\x80\x80\x80\x01",  // A length of five bytes.
        ] {
            assert_eq!(decode(bad), Err(MqttError::Malformed), "{bad:x?}");
        }
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(10);
        for _ in 0..200_000 {
            let mut data: std::vec::Vec<u8> = (0..rng.below(40)).map(|_| rng.next() as u8).collect();
            if !data.is_empty() {
                data[0] = (data[0] & 0xf) | ([2, 3, 4, 9, 11, 13][rng.below(6) as usize] << 4);
            }
            if data.len() > 1 {
                data[1] &= 0x3f;
            }
            let _ = decode(&data);
        }
    }
}
