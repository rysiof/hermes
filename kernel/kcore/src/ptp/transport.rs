//! PTP's messages in Ethernet frames, by IEEE 1588-2019's annex E (on Ethernet itself) or annex C (in UDP
//! over IPv4), to the multicast addresses each has.

use super::message::{DELAY_REQ, PDELAY_REQ, PDELAY_RESP, SYNC};
use super::port::{DelayMechanism, State, Tx};
use crate::net::wire::{
    ETHERNET_HEADER, ETHERTYPE_IPV4, Ethernet, IPV4_HEADER, Ipv4, Ipv4Write, MIN_FRAME, PROTO_UDP, UDP_HEADER, Udp,
    write_ethernet, write_ipv4, write_udp,
};
use core::net::{IpAddr, Ipv4Addr};

pub const ETHERTYPE_PTP: u16 = 0x88f7;
/// Annex E's: everything but the peer delay mechanism's messages.
pub const PRIMARY_MAC: [u8; 6] = [0x01, 0x1b, 0x19, 0x00, 0x00, 0x00];
/// Annex E's for peer delay, which 802.1AS uses for everything, as bridges don't pass it on.
pub const PDELAY_MAC: [u8; 6] = [0x01, 0x80, 0xc2, 0x00, 0x00, 0x0e];
/// Annex C's.
pub const PRIMARY_IPV4: Ipv4Addr = Ipv4Addr::new(224, 0, 1, 129);
pub const PDELAY_IPV4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 107);
pub const EVENT_PORT: u16 = 319;
pub const GENERAL_PORT: u16 = 320;
/// What multicast PTP over IPv4 is sent with, so it stays on the link, as linuxptp's `udp_ttl` has it.
const TTL: u8 = 1;

/// How messages go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    /// Annex E, by its EtherType. `gptp` sends everything to the peer delay address.
    Ethernet { gptp: bool },
    /// Annex C, from this address.
    UdpIpv4 { address: Ipv4Addr },
}

/// The most a frame made here can be.
pub const MAX_FRAME: usize = ETHERNET_HEADER + IPV4_HEADER + UDP_HEADER + super::message::MAX_MESSAGE;

fn multicast_mac(address: Ipv4Addr) -> [u8; 6] {
    let o = address.octets();
    [0x01, 0x00, 0x5e, o[1] & 0x7f, o[2], o[3]]
}

/// Puts the message `transmit` wrote, already at `out[offset(transport)..]`, in a frame from `mac`, and
/// returns the frame's length.
pub fn frame(transport: Transport, mac: [u8; 6], tx: &Tx, ip_id: u16, out: &mut [u8]) -> usize {
    let length = match transport {
        Transport::Ethernet { gptp } => {
            let dst = if gptp || tx.peer { PDELAY_MAC } else { PRIMARY_MAC };
            write_ethernet(out, dst, mac, ETHERTYPE_PTP);
            ETHERNET_HEADER + tx.length
        }
        Transport::UdpIpv4 { address } => {
            let dst = if tx.peer { PDELAY_IPV4 } else { PRIMARY_IPV4 };
            let port = if tx.event { EVENT_PORT } else { GENERAL_PORT };
            let udp_len = UDP_HEADER + tx.length;
            let udp_at = ETHERNET_HEADER + IPV4_HEADER;
            write_udp(
                &mut out[udp_at..udp_at + udp_len],
                IpAddr::V4(address),
                IpAddr::V4(dst),
                port,
                port,
            );
            write_ipv4(
                &mut out[ETHERNET_HEADER..],
                &Ipv4Write {
                    src: address,
                    dst,
                    protocol: PROTO_UDP,
                    ttl: TTL,
                    id: ip_id,
                    // As Linux sends them, and ptp4l's are.
                    dont_fragment: true,
                    more_fragments: false,
                    fragment_offset: 0,
                    payload_len: udp_len,
                },
            );
            write_ethernet(out, multicast_mac(dst), mac, ETHERTYPE_IPV4);
            udp_at + udp_len
        }
    };
    if length < MIN_FRAME {
        out[length..MIN_FRAME].fill(0);
        MIN_FRAME
    } else {
        length
    }
}

/// Where in a frame `transmit` should write the message.
pub fn offset(transport: Transport) -> usize {
    match transport {
        Transport::Ethernet { .. } => ETHERNET_HEADER,
        Transport::UdpIpv4 { .. } => ETHERNET_HEADER + IPV4_HEADER + UDP_HEADER,
    }
}

/// The PTP message in a frame, if it carries one this port should hear: to one of PTP's multicast addresses
/// or this one, and on PTP's ports for UDP.
pub fn unframe(transport: Transport, mac: [u8; 6], frame: &[u8]) -> Option<&[u8]> {
    let ethernet = Ethernet::parse(frame)?;
    if ethernet.src == mac {
        return None;
    }
    match transport {
        Transport::Ethernet { .. } => {
            let wanted = ethernet.dst == mac || ethernet.dst == PRIMARY_MAC || ethernet.dst == PDELAY_MAC;
            (ethernet.ethertype == ETHERTYPE_PTP && wanted).then_some(ethernet.payload)
        }
        Transport::UdpIpv4 { address } => {
            if ethernet.ethertype != ETHERTYPE_IPV4 {
                return None;
            }
            let ip = Ipv4::parse(ethernet.payload)?;
            if ip.protocol != PROTO_UDP || ip.is_fragment() {
                return None;
            }
            if ip.dst != PRIMARY_IPV4 && ip.dst != PDELAY_IPV4 && ip.dst != address {
                return None;
            }
            let udp = Udp::parse(ip.payload, IpAddr::V4(ip.src), IpAddr::V4(ip.dst))?;
            matches!(udp.dst_port, EVENT_PORT | GENERAL_PORT).then_some(udp.payload)
        }
    }
}

/// Which message a controller that timestamps only one kind on arrival, as QEMU's 82576 does, is to watch for
/// next, as the first byte of its header: transportSpecific, 1 for gPTP, and messageType. The one whose arrival
/// is a measurement this port is waiting on: a Pdelay_Resp just after asking for one, a Sync while following a
/// master, and otherwise what a master's asked for, Delay_Req or Pdelay_Req.
pub fn stamp_kind(gptp: bool, delay: DelayMechanism, state: State, awaiting_pdelay_resp: bool) -> u8 {
    let kind = if awaiting_pdelay_resp && delay == DelayMechanism::P2P {
        PDELAY_RESP
    } else if matches!(state, State::Slave | State::Uncalibrated) {
        SYNC
    } else if delay == DelayMechanism::P2P {
        PDELAY_REQ
    } else {
        DELAY_REQ
    };
    u8::from(gptp) << 4 | kind
}

#[cfg(test)]
mod stamp_kind_tests {
    use super::*;

    #[test]
    fn the_kind_watched_for_is_the_measurement_waited_on() {
        use DelayMechanism::{E2E, P2P};
        assert_eq!(stamp_kind(true, P2P, State::Slave, true), 0x13);
        assert_eq!(stamp_kind(true, P2P, State::Slave, false), 0x10);
        assert_eq!(stamp_kind(true, P2P, State::Uncalibrated, false), 0x10);
        assert_eq!(stamp_kind(true, P2P, State::Master, false), 0x12);
        assert_eq!(stamp_kind(true, P2P, State::Listening, true), 0x13);
        assert_eq!(stamp_kind(false, E2E, State::Slave, false), 0x00);
        // E2E has no Pdelay_Resp to wait on, whatever it's told.
        assert_eq!(stamp_kind(false, E2E, State::Slave, true), 0x00);
        assert_eq!(stamp_kind(false, E2E, State::Master, false), 0x01);
    }
}
