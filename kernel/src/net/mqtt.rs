//! An MQTT 3.1.1 client, after Zephyr's `net/lib/mqtt`, on a TCP stream, or with `CONFIG_MQTT_LIB_TLS` on
//! TLS. It has one buffer each way, of `N` bytes, as long as the longest packet it's going to see. There's
//! QoS 0 and 1, with clean sessions only, so a QoS 1 message whose connection is lost isn't sent again by
//! this, and no will or credentials. A message that comes while this waits for an acknowledgment of its own waits
//! in turn, in that buffer, for `receive`, and isn't acknowledged until it's handed over.
//!
//! A packet that time runs out on part way is finished by the next call, whatever that's for, as the broker would take
//! anything else for the rest of it. So a `publish` that has timed out may still arrive.

use super::socket::{SocketError, TcpStream};
use super::stream::ByteStream;
use crate::net::Deadline;
use crate::time::{self, Timeout};
use core::net::SocketAddr;
pub use hermes_kcore::net::mqtt::Qos;
use hermes_kcore::net::mqtt::{
    DISCONNECT_PACKET, MqttError, PINGREQ_PACKET, Packet, decode, encode_connect, encode_puback, encode_publish,
    encode_subscribe, encode_unsubscribe,
};

/// Why something didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClientError {
    /// The connection underneath.
    Socket(SocketError),
    /// The broker said something that isn't MQTT, or more than fits.
    Protocol(MqttError),
    /// The broker refused the connection, with this code.
    Refused(u8),
    /// The broker refused a subscription.
    NotSubscribed,
    /// The broker's gone quiet, past what keep-alive allows.
    Unresponsive,
    /// The connection has ended.
    Closed,
    /// TLS went wrong.
    #[cfg(CONFIG_MQTT_LIB_TLS)]
    Tls(super::tls::TlsStreamError),
}

impl From<SocketError> for ClientError {
    fn from(error: SocketError) -> Self {
        Self::Socket(error)
    }
}

/// What the socket underneath says stays the socket's, so that a timeout is still a timeout.
#[cfg(CONFIG_MQTT_LIB_TLS)]
impl From<super::tls::TlsStreamError> for ClientError {
    fn from(error: super::tls::TlsStreamError) -> Self {
        match error {
            super::tls::TlsStreamError::Socket(error) => Self::Socket(error),
            other => Self::Tls(other),
        }
    }
}

impl ClientError {
    /// Whether it's only that time ran out.
    fn is_timeout(self) -> bool {
        matches!(self, Self::Socket(SocketError::TimedOut | SocketError::WouldBlock))
    }
}

impl From<MqttError> for ClientError {
    fn from(error: MqttError) -> Self {
        Self::Protocol(error)
    }
}

/// A message that's come, with its topic and payload in the client's buffer until the next call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Message<'a> {
    pub topic: &'a [u8],
    pub payload: &'a [u8],
}

/// A connection to a broker, over TCP unless it says otherwise.
pub struct Client<const N: usize, S = TcpStream> {
    stream: S,
    rx: [u8; N],
    rx_used: usize,
    /// How much of the front of `rx` was the last thing handed over, and has to go before reading more.
    rx_handed_over: usize,
    /// The packet being written, `tx_used` bytes of it, `tx_sent` of which have gone.
    tx: [u8; N],
    tx_used: usize,
    tx_sent: usize,
    next_id: u16,
    keep_alive_ms: u64,
    last_sent: u64,
    last_heard: u64,
    ping_out: bool,
    missed: u32,
}

impl<const N: usize> Client<N> {
    /// Connects, and has the broker agree. Keep-alive is in seconds, with 0 for none.
    pub fn connect(
        server: SocketAddr,
        client_id: &[u8],
        keep_alive: u16,
        timeout: Timeout,
    ) -> Result<Self, ClientError> {
        let deadline = Deadline::new(timeout);
        let stream = TcpStream::connect(server, deadline.remaining())?;
        Self::start(stream, client_id, keep_alive, deadline)
    }
}

#[cfg(CONFIG_MQTT_LIB_TLS)]
impl<'a, const N: usize> Client<N, super::tls::TlsStream<'a>> {
    /// As [`Client::connect`], over TLS: MQTTS, with the broker's certificate checked by `tls`.
    pub fn connect_tls(
        server: SocketAddr,
        tls: super::tls::ClientConfig<'a>,
        client_id: &[u8],
        keep_alive: u16,
        timeout: Timeout,
    ) -> Result<Self, ClientError> {
        let deadline = Deadline::new(timeout);
        let stream = super::tls::TlsStream::connect(server, tls, deadline.remaining())?;
        Self::start(stream, client_id, keep_alive, deadline)
    }
}

impl<const N: usize, S: ByteStream> Client<N, S>
where
    ClientError: From<S::Error>,
{
    /// As [`Client::connect`], over a stream there already is, to a broker that's heard nothing on it.
    pub fn connect_over(stream: S, client_id: &[u8], keep_alive: u16, timeout: Timeout) -> Result<Self, ClientError> {
        Self::start(stream, client_id, keep_alive, Deadline::new(timeout))
    }

    fn start(stream: S, client_id: &[u8], keep_alive: u16, deadline: Deadline) -> Result<Self, ClientError> {
        let now = time::uptime_millis();
        let mut client = Self {
            stream,
            rx: [0; N],
            rx_used: 0,
            rx_handed_over: 0,
            tx: [0; N],
            tx_used: 0,
            tx_sent: 0,
            next_id: 1,
            keep_alive_ms: u64::from(keep_alive) * 1000,
            last_sent: now,
            last_heard: now,
            ping_out: false,
            missed: 0,
        };
        client.send(deadline, |out| encode_connect(out, client_id, keep_alive))?;
        let code = client.answer(deadline, |parsed| match parsed {
            Parsed::ConnAck(code) => Some(code),
            _ => None,
        })?;
        if code == 0 {
            Ok(client)
        } else {
            Err(ClientError::Refused(code))
        }
    }

    /// Writes what's left of the packet that's being written.
    fn finish(&mut self, deadline: Deadline) -> Result<(), ClientError> {
        while self.tx_sent < self.tx_used {
            let count = self
                .stream
                .write(&self.tx[self.tx_sent..self.tx_used], deadline.remaining())?;
            self.tx_sent += count;
            self.last_sent = time::uptime_millis();
        }
        Ok(())
    }

    /// Writes a packet, once the one before is finished.
    fn send(
        &mut self,
        deadline: Deadline,
        encode: impl FnOnce(&mut [u8]) -> Result<usize, MqttError>,
    ) -> Result<(), ClientError> {
        self.finish(deadline)?;
        self.tx_used = encode(&mut self.tx)?;
        self.tx_sent = 0;
        self.finish(deadline)
    }

    /// As `send`, for a packet of a few bytes that's the same each time.
    fn send_short(&mut self, packet: &[u8], deadline: Deadline) -> Result<(), ClientError> {
        self.send(deadline, |out| {
            let out = out.get_mut(..packet.len()).ok_or(MqttError::TooLong)?;
            out.copy_from_slice(packet);
            Ok(packet.len())
        })
    }

    fn fresh_id(&mut self) -> u16 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        id
    }

    /// How many messages have been let go unread and unacknowledged, for want of room for them in the buffer beside
    /// an acknowledgment this was waiting for.
    ///
    /// They're lost to this client. A broker doesn't send again on the same connection what it's had no
    /// acknowledgment of, and sessions here are clean ones, so there's nothing kept for the next. Until the connection
    /// ends, each at QoS 1 also stays one of the messages the broker has in flight, and a broker with a limit to those
    /// stops sending at QoS 1 once it's reached. So with this rising, connect and subscribe again, and have an `N` that
    /// holds what may come while something's being waited for.
    pub fn missed(&self) -> u32 {
        self.missed
    }

    /// Sends a message. At least once, that's after the broker has acknowledged it.
    pub fn publish(&mut self, topic: &[u8], payload: &[u8], qos: Qos, timeout: Timeout) -> Result<(), ClientError> {
        let deadline = Deadline::new(timeout);
        let id = self.fresh_id();
        self.send(deadline, |out| encode_publish(out, topic, payload, qos, id))?;
        if qos == Qos::AtMostOnce {
            return Ok(());
        }
        self.answer(deadline, |parsed| (parsed == Parsed::PubAck(id)).then_some(()))
    }

    pub fn subscribe(&mut self, topic: &[u8], qos: Qos, timeout: Timeout) -> Result<(), ClientError> {
        let deadline = Deadline::new(timeout);
        let id = self.fresh_id();
        self.send(deadline, |out| encode_subscribe(out, topic, qos, id))?;
        let granted = self.answer(deadline, |parsed| match parsed {
            Parsed::SubAck(got, granted) if got == id => Some(granted),
            _ => None,
        })?;
        if granted {
            Ok(())
        } else {
            Err(ClientError::NotSubscribed)
        }
    }

    pub fn unsubscribe(&mut self, topic: &[u8], timeout: Timeout) -> Result<(), ClientError> {
        let deadline = Deadline::new(timeout);
        let id = self.fresh_id();
        self.send(deadline, |out| encode_unsubscribe(out, topic, id))?;
        self.answer(deadline, |parsed| (parsed == Parsed::UnsubAck(id)).then_some(()))
    }

    /// Waits for a message, keeping the connection alive meanwhile. `Ok(None)` is time running out.
    pub fn receive(&mut self, timeout: Timeout) -> Result<Option<Message<'_>>, ClientError> {
        let deadline = Deadline::new(timeout);
        loop {
            match self.next_packet_keeping_alive(deadline) {
                Ok(Some(Parsed::Publish(range))) => {
                    let (topic, payload) = range;
                    return Ok(Some(Message {
                        topic: &self.rx[topic.0..topic.1],
                        payload: &self.rx[payload.0..payload.1],
                    }));
                }
                Ok(Some(_)) => {}
                Ok(None) => return Ok(None),
                Err(error) if error.is_timeout() => return Ok(None),
                Err(other) => return Err(other),
            }
        }
    }

    /// Says goodbye, and has that be the end of it.
    pub fn disconnect(mut self, timeout: Timeout) -> Result<(), ClientError> {
        let deadline = Deadline::new(timeout);
        self.send_short(&DISCONNECT_PACKET, deadline)?;
        self.stream.shutdown(deadline.remaining())?;
        Ok(())
    }

    fn keep_alive(&mut self, deadline: Deadline) -> Result<(), ClientError> {
        if self.keep_alive_ms == 0 {
            return Ok(());
        }
        let now = time::uptime_millis();
        // MQTT-3.1.2-24: one and a half times is when a broker gives up, so this does the same.
        if now.saturating_sub(self.last_heard) > self.keep_alive_ms * 3 / 2 && self.ping_out {
            return Err(ClientError::Unresponsive);
        }
        if now.saturating_sub(self.last_sent) >= self.keep_alive_ms / 2 && !self.ping_out {
            self.finish(deadline)?;
            // From here it's sent, if not all of it yet.
            self.ping_out = true;
            self.send_short(&PINGREQ_PACKET, deadline)?;
        }
        Ok(())
    }

    fn next_packet_keeping_alive(&mut self, deadline: Deadline) -> Result<Option<Parsed>, ClientError> {
        // Looks up every so often so that a long wait keeps the connection going.
        loop {
            let slice = if self.keep_alive_ms == 0 {
                deadline.remaining()
            } else {
                Timeout::from_millis((self.keep_alive_ms / 4).max(10))
            };
            let limit = match (slice, deadline.remaining()) {
                (Timeout::Ticks(a), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
                (Timeout::NoWait, _) | (_, Timeout::NoWait) => Timeout::NoWait,
                (Timeout::Forever, other) | (other, Timeout::Forever) => other,
            };
            let slice = Deadline::new(limit);
            match self.keep_alive(slice).and_then(|()| self.next_packet(slice)) {
                Err(error) if error.is_timeout() => {
                    if deadline.passed() {
                        return Ok(None);
                    }
                }
                other => return other,
            }
        }
    }

    /// Takes `length` bytes out of the buffer at `at`, for what's behind them to follow what's before.
    fn take_out(&mut self, at: usize, length: usize) {
        self.rx.copy_within(at + length..self.rx_used, at);
        self.rx_used -= length;
    }

    /// Reads more of what the broker says, onto the end of the buffer, which has room.
    fn read_more(&mut self, deadline: Deadline) -> Result<(), ClientError> {
        let count = self.stream.read(&mut self.rx[self.rx_used..], deadline.remaining())?;
        if count == 0 {
            return Err(ClientError::Closed);
        }
        self.rx_used += count;
        Ok(())
    }

    /// Reads packets until one that `wanted` makes something of. Messages among them stay at the front of the buffer,
    /// for `receive`. If they fill it, the oldest is let go, unacknowledged, as the answer has to get in.
    fn answer<T>(&mut self, deadline: Deadline, wanted: impl Fn(Parsed) -> Option<T>) -> Result<T, ClientError> {
        let handed_over = core::mem::take(&mut self.rx_handed_over);
        self.take_out(0, handed_over);
        // Where the messages kept end.
        let mut kept = 0;
        loop {
            let Some((packet, length)) = decode(&self.rx[kept..self.rx_used])? else {
                if self.rx_used == N {
                    let Some((_, oldest)) = decode(&self.rx[..kept])? else {
                        return Err(ClientError::Protocol(MqttError::TooLong));
                    };
                    self.take_out(0, oldest);
                    kept -= oldest;
                    self.missed = self.missed.saturating_add(1);
                }
                self.read_more(deadline)?;
                continue;
            };
            self.last_heard = time::uptime_millis();
            let parsed = match packet {
                Packet::Publish { .. } => {
                    kept += length;
                    continue;
                }
                Packet::ConnAck { code, .. } => Parsed::ConnAck(code),
                Packet::PubAck { packet_id } => Parsed::PubAck(packet_id),
                Packet::SubAck { packet_id, codes } => {
                    Parsed::SubAck(packet_id, codes.iter().all(|code| *code != 0x80))
                }
                Packet::UnsubAck { packet_id } => Parsed::UnsubAck(packet_id),
                Packet::PingResp => {
                    self.ping_out = false;
                    Parsed::Other
                }
            };
            self.take_out(kept, length);
            if let Some(answer) = wanted(parsed) {
                return Ok(answer);
            }
        }
    }

    /// Reads whatever packet comes next, and deals with what it can.
    fn next_packet(&mut self, deadline: Deadline) -> Result<Option<Parsed>, ClientError> {
        self.finish(deadline)?;
        let handed_over = core::mem::take(&mut self.rx_handed_over);
        self.take_out(0, handed_over);
        loop {
            if let Some((packet, consumed)) = decode(&self.rx[..self.rx_used])? {
                self.last_heard = time::uptime_millis();
                self.rx_handed_over = consumed;
                let base = self.rx.as_ptr() as usize;
                let offset = |slice: &[u8]| {
                    let start = slice.as_ptr() as usize - base;
                    (start, start + slice.len())
                };
                let parsed = match packet {
                    Packet::Publish {
                        topic,
                        payload,
                        packet_id,
                        ..
                    } => {
                        let range = (offset(topic), offset(payload));
                        if let Some(id) = packet_id {
                            let mut ack = [0; 4];
                            encode_puback(&mut ack, id);
                            match self.send_short(&ack, deadline) {
                                Ok(()) => {}
                                // It's begun, and the next call finishes it: the message has come all the same.
                                Err(error) if error.is_timeout() => {}
                                Err(error) => return Err(error),
                            }
                        }
                        Parsed::Publish(range)
                    }
                    Packet::PingResp => {
                        self.ping_out = false;
                        Parsed::Other
                    }
                    // To something this is no longer waiting for.
                    _ => Parsed::Other,
                };
                return Ok(Some(parsed));
            }
            if self.rx_used == N {
                return Err(ClientError::Protocol(MqttError::TooLong));
            }
            self.read_more(deadline)?;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Parsed {
    ConnAck(u8),
    Publish(((usize, usize), (usize, usize))),
    PubAck(u16),
    SubAck(u16, bool),
    UnsubAck(u16),
    Other,
}
