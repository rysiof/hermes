//! A CoAP client, after Zephyr's `net/lib/coap`: requests with retransmission, as RFC 7252 §4 has it, on a UDP
//! socket. It only ever has one request going at a time, so there's no multiplexing. Separate responses are
//! dealt with, and block-wise transfer, Observe and any server aren't here: an answer too long for a server to send
//! in one message is an error, not its first block.

use super::socket::{SocketError, UdpSocket};
use crate::net::Deadline;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use hermes_kcore::net::coap::{ACK_TIMEOUT_MS, Builder, CoapError, EMPTY, Kind, MAX_RETRANSMIT, Message};
pub use hermes_kcore::net::coap::{Code, DELETE, GET, POST, PUT};

/// How long a datagram can be, either way.
const MAX_MESSAGE: usize = 1152;

/// Why something didn't work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RequestError {
    Socket(SocketError),
    /// It won't go in a datagram, or the path's no good.
    Coap(CoapError),
    /// All the retransmissions have gone, with no answer.
    TimedOut,
    /// The server said it doesn't know what this is about.
    Reset,
    /// The answer, which has this code, can't be understood without an option of this number, which this end doesn't
    /// know. 23, Block2, says it's a block of a longer one. With 4.13, 27, Block1, says how long a block of the
    /// request may be, so what was sent is too long for the server.
    Option {
        number: u16,
        code: Code,
    },
}

/// A client's socket, for one server.
pub struct Client {
    socket: UdpSocket,
    next_id: u16,
}

impl Client {
    pub fn new(server: SocketAddr) -> Result<Self, RequestError> {
        let local = match server {
            SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let socket = UdpSocket::bind(SocketAddr::new(local, 0)).map_err(RequestError::Socket)?;
        socket.connect(server).map_err(RequestError::Socket)?;
        let mut id = [0; 2];
        crate::random::fill(&mut id);
        Ok(Self {
            socket,
            next_id: u16::from_le_bytes(id),
        })
    }

    /// Makes a request and waits for the answer, sending it again as long as there's none, and says what code
    /// came back and how much of the buffer it filled. What's too long for the buffer is cut short.
    pub fn request(
        &mut self,
        code: Code,
        path: &str,
        payload: &[u8],
        out: &mut [u8],
        timeout: Timeout,
    ) -> Result<(Code, usize), RequestError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut token = [0; 4];
        crate::random::fill(&mut token);
        let mut request = [0; MAX_MESSAGE];
        let mut builder =
            Builder::new(&mut request, Kind::Confirmable, code, id, &token).map_err(RequestError::Coap)?;
        builder.path(path).map_err(RequestError::Coap)?;
        let length = builder.finish(payload).map_err(RequestError::Coap)?;
        let deadline = Deadline::new(timeout);
        let mut wait = ACK_TIMEOUT_MS;
        let mut acknowledged = false;
        let mut answer = [0; MAX_MESSAGE];
        for attempt in 0..=MAX_RETRANSMIT {
            if !acknowledged {
                self.socket
                    .send(&request[..length], deadline.remaining())
                    .map_err(RequestError::Socket)?;
            }
            let this_try = Deadline::new(Timeout::from_millis(wait));
            loop {
                let limit = match (this_try.remaining(), deadline.remaining()) {
                    (Timeout::Ticks(a), Timeout::Ticks(b)) => Timeout::Ticks(a.min(b)),
                    (Timeout::NoWait, _) | (_, Timeout::NoWait) => Timeout::NoWait,
                    (Timeout::Forever, other) | (other, Timeout::Forever) => other,
                };
                let count = match self.socket.recv_from(&mut answer, limit) {
                    Ok((count, _)) => count,
                    Err(SocketError::TimedOut | SocketError::WouldBlock) => break,
                    Err(other) => return Err(RequestError::Socket(other)),
                };
                let Ok(message) = Message::parse(&answer[..count]) else {
                    continue;
                };
                match (message.kind, message.code) {
                    (Kind::Reset, _) if message.id == id => return Err(RequestError::Reset),
                    // That it's on its way, in a separate response: no more retransmitting.
                    (Kind::Acknowledgement, EMPTY) if message.id == id => acknowledged = true,
                    _ if message.token == token => {
                        let unknown = message.critical_option();
                        if message.kind == Kind::Confirmable {
                            let mut ack = [0; 4];
                            let kind = if unknown.is_some() {
                                Kind::Reset
                            } else {
                                Kind::Acknowledgement
                            };
                            let empty = Builder::new(&mut ack, kind, EMPTY, message.id, &[])
                                .and_then(|builder| builder.finish(&[]))
                                .map_err(RequestError::Coap)?;
                            let _ = self.socket.send(&ack[..empty], deadline.remaining());
                        }
                        if let Some(number) = unknown {
                            return Err(RequestError::Option {
                                number,
                                code: message.code,
                            });
                        }
                        let copied = message.payload.len().min(out.len());
                        out[..copied].copy_from_slice(&message.payload[..copied]);
                        return Ok((message.code, copied));
                    }
                    _ => {}
                }
            }
            if deadline.passed() {
                break;
            }
            if attempt < MAX_RETRANSMIT {
                wait *= 2;
            }
        }
        Err(RequestError::TimedOut)
    }
}
