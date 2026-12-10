//! `net_mgmt`'s address events and the connection manager's connectivity, after Zephyr's `net/ip/net_mgmt.c`
//! and `net/conn_mgr`: from what addresses each interface has, now and before, what's been added and taken
//! away, and whether the host has gone from having no usable address to having one, or back.
//!
//! As Zephyr's connection manager has it, the host is connected (`NET_EVENT_L4_CONNECTED`) while any
//! interface has an IPv4 address or an IPv6 address that isn't link-local, as a link-local one reaches no
//! further than its link; and disconnected (`NET_EVENT_L4_DISCONNECTED`) when the last of those goes.

use core::net::{Ipv4Addr, Ipv6Addr};

/// How many IPv6 addresses of an interface's are looked at.
pub const V6: usize = 4;

/// The addresses an interface has, ready for use.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Addresses {
    pub v4: Option<Ipv4Addr>,
    pub v6: [Option<Ipv6Addr>; V6],
}

impl Addresses {
    fn reaches_beyond_its_link(&self) -> bool {
        self.v4.is_some() || self.v6.iter().flatten().any(|address| !address.is_unicast_link_local())
    }
}

/// What changed, as Zephyr's `NET_EVENT_*` say it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// `NET_EVENT_IPV4_ADDR_ADD`, on an interface.
    Ipv4Added(usize, Ipv4Addr),
    /// `NET_EVENT_IPV4_ADDR_DEL`.
    Ipv4Removed(usize, Ipv4Addr),
    /// `NET_EVENT_IPV6_ADDR_ADD`.
    Ipv6Added(usize, Ipv6Addr),
    /// `NET_EVENT_IPV6_ADDR_DEL`.
    Ipv6Removed(usize, Ipv6Addr),
    /// `NET_EVENT_L4_CONNECTED`.
    Connected,
    /// `NET_EVENT_L4_DISCONNECTED`.
    Disconnected,
}

/// What `IFACES` interfaces had last time.
#[derive(Clone, Copy, Debug)]
pub struct Tracker<const IFACES: usize> {
    last: [Addresses; IFACES],
    connected: bool,
}

impl<const IFACES: usize> Tracker<IFACES> {
    pub const fn new() -> Self {
        Self {
            last: [Addresses {
                v4: None,
                v6: [None; V6],
            }; IFACES],
            connected: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Compares what each interface has now with what it had, and says each change: removals before
    /// additions, an interface at a time, and then connectivity, if that's changed.
    pub fn update(&mut self, now: &[Addresses; IFACES], mut emit: impl FnMut(Event)) {
        for (index, (before, after)) in self.last.iter().zip(now).enumerate() {
            if before.v4 != after.v4 {
                if let Some(old) = before.v4 {
                    emit(Event::Ipv4Removed(index, old));
                }
                if let Some(new) = after.v4 {
                    emit(Event::Ipv4Added(index, new));
                }
            }
            for old in before.v6.iter().flatten() {
                if !after.v6.contains(&Some(*old)) {
                    emit(Event::Ipv6Removed(index, *old));
                }
            }
            for new in after.v6.iter().flatten() {
                if !before.v6.contains(&Some(*new)) {
                    emit(Event::Ipv6Added(index, *new));
                }
            }
        }
        self.last = *now;
        let connected = now.iter().any(Addresses::reaches_beyond_its_link);
        if connected != self.connected {
            self.connected = connected;
            emit(if connected {
                Event::Connected
            } else {
                Event::Disconnected
            });
        }
    }
}

impl<const IFACES: usize> Default for Tracker<IFACES> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
    const GLOBAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    const V4: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);

    fn changes(tracker: &mut Tracker<2>, now: [Addresses; 2]) -> Vec<Event> {
        let mut out = Vec::new();
        tracker.update(&now, |event| out.push(event));
        out
    }

    #[test]
    fn a_link_local_address_alone_isnt_connected_and_the_first_routable_one_is() {
        let mut tracker = Tracker::<2>::new();
        let mut now = [Addresses::default(); 2];
        now[0].v6[0] = Some(LINK_LOCAL);
        assert_eq!(changes(&mut tracker, now), [Event::Ipv6Added(0, LINK_LOCAL)]);
        assert!(!tracker.is_connected());
        now[1].v4 = Some(V4);
        assert_eq!(changes(&mut tracker, now), [Event::Ipv4Added(1, V4), Event::Connected]);
        now[0].v6[1] = Some(GLOBAL);
        assert_eq!(
            changes(&mut tracker, now),
            [Event::Ipv6Added(0, GLOBAL)],
            "connected already"
        );
        now[1].v4 = None;
        assert_eq!(
            changes(&mut tracker, now),
            [Event::Ipv4Removed(1, V4)],
            "still, by IPv6"
        );
        now[0].v6[1] = None;
        assert_eq!(
            changes(&mut tracker, now),
            [Event::Ipv6Removed(0, GLOBAL), Event::Disconnected]
        );
        assert!(changes(&mut tracker, now).is_empty(), "nothing's changed");
    }

    #[test]
    fn a_changed_address_is_one_taken_away_and_one_added() {
        let mut tracker = Tracker::<2>::new();
        let mut now = [Addresses::default(); 2];
        now[0].v4 = Some(V4);
        changes(&mut tracker, now);
        let other = Ipv4Addr::new(10, 0, 2, 16);
        now[0].v4 = Some(other);
        assert_eq!(
            changes(&mut tracker, now),
            [Event::Ipv4Removed(0, V4), Event::Ipv4Added(0, other)]
        );
        // An address that moves slot is the same address.
        now[0].v6 = [None, Some(GLOBAL), None, None];
        changes(&mut tracker, now);
        now[0].v6 = [Some(GLOBAL), None, None, None];
        assert!(changes(&mut tracker, now).is_empty());
    }
}
