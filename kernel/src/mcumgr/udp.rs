//! SMP over UDP, as Zephyr's MCUmgr UDP transport: one packet a datagram, with no framing, on port 1337,
//! answered to whoever sent it. With `CONFIG_MCUMGR_TRANSPORT_UDP_DTLS`, one packet a DTLS record instead,
//! from one client at a time, with what's under `CONFIG_MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG`, and nothing in
//! the clear.

use super::{BUFFER, after, handle};
use crate::net::socket::UdpSocket;
use crate::time::Timeout;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Zephyr's `CONFIG_MCUMGR_TRANSPORT_UDP_PORT`'s default.
pub const PORT: u16 = 1337;

/// Answers SMP on UDP, on every address, for ever. The network has to be up already.
#[cfg(not(CONFIG_MCUMGR_TRANSPORT_UDP_DTLS))]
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

/// How long a DTLS client may say nothing before the next may have the port: Zephyr's
/// `NET_SOCKETS_DTLS_TIMEOUT`'s default.
#[cfg(CONFIG_MCUMGR_TRANSPORT_UDP_DTLS)]
const IDLE: Timeout = Timeout::from_millis(5000);

/// Answers SMP over DTLS on UDP, on every address, for ever, one client at a time. The network has to be
/// up, and the tag's PSK added, already: without one it waits until there is.
///
/// Only PSK suites: with a certificate's, any client at all could have the handshake, as there are no
/// client certificates to ask for, and SMP would be anyone's to upload and reset with. Zephyr's
/// `MCUMGR_TRANSPORT_UDP_DTLS_CLIENT_AUTH` is what would make certificates safe here, and isn't.
#[cfg(CONFIG_MCUMGR_TRANSPORT_UDP_DTLS)]
pub fn serve() -> ! {
    use crate::net::dtls::{DtlsConfig, DtlsSocket};
    use crate::net::tls::{CipherSuite, TlsStreamError};
    use crate::net::tls_credentials::Credentials;
    const SUITES: &[CipherSuite] = &[CipherSuite::PskAes128Ccm8, CipherSuite::PskAes128GcmSha256];
    const DTLS: DtlsConfig = DtlsConfig {
        max_datagram: 1400,
        ..DtlsConfig::DEFAULT
    };
    let tag = hermes_config::MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG;
    let mut request = [0u8; BUFFER];
    let mut response = [0u8; BUFFER];
    loop {
        let credentials = match Credentials::from_tags(&[tag]) {
            Ok(credentials) if credentials.has_psk() => credentials,
            _ => {
                crate::time::sleep(1000);
                continue;
            }
        };
        let socket =
            UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT)).expect("port 1337 is taken");
        let Ok(mut session) = DtlsSocket::accept(socket, credentials.server_config(SUITES), DTLS, Timeout::Forever)
        else {
            // A handshake that failed, which its alert has said: the port's free for the next.
            continue;
        };
        loop {
            let length = match session.recv(&mut request, IDLE) {
                Ok(0) | Err(_) => break,
                Ok(length) => length,
            };
            let (size, action) = handle(&request[..length], &mut response);
            if size == 0 {
                continue;
            }
            match session.send(&response[..size], Timeout::from_millis(1000)) {
                Ok(()) | Err(TlsStreamError::Socket(_)) => {}
                Err(_) => break,
            }
            after(action);
        }
    }
}
