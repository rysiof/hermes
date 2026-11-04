//! SMP over UDP, as Zephyr's MCUmgr UDP transport: one packet a datagram, with no framing, on port 1337,
//! answered to whoever sent it.

use super::{BUFFER, after, handle};
use crate::net::socket::UdpSocket;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Zephyr's `CONFIG_MCUMGR_TRANSPORT_UDP_PORT`'s default.
pub const PORT: u16 = 1337;

/// Answers SMP on UDP, on every address, for ever. The network has to be up already.
pub fn serve() -> ! {
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT)).expect("port 1337 is taken");
    let mut request = [0u8; BUFFER];
    let mut response = [0u8; BUFFER];
    loop {
        let Ok((length, from)) = socket.recv_from(&mut request, Timeout::Forever) else {
            continue;
        };
        let (size, action) = handle(&request[..length], &mut response);
        if size == 0 {
            continue;
        }
        // An answer that can't be sent is as lost as the request might have been: the client asks again.
        let _ = socket.send_to(&response[..size], from, Timeout::from_millis(1000));
        after(action);
    }
}
