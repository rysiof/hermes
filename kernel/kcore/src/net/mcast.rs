//! Multicast membership, a host's side of it: IGMP (RFC 2236's version 2 and RFC 3376's version 3) for IPv4,
//! and MLD (RFC 2710's version 1 and RFC 3810's version 2) for IPv6, after Zephyr's `NET_IPV4_IGMP` and
//! `NET_IPV6_MLD`.
//!
//! An interface's [`Memberships`] are the groups it has joined, each with how many have asked for it, and
//! what's still to be said about it: the reports a join or a leave sends [robustness] times, and the answer a
//! query wants by a time picked at random within what the query allows. [`Memberships::next`] writes the next
//! message that's due, and the stack puts it in a packet. Only any-source membership is had, as Zephyr's: a
//! group is joined from everyone (EXCLUDE with no sources) or not at all, so no source lists are ever sent.
//!
//! **Versions.** Reports are IGMPv3 and MLDv2, and IGMPv2 and MLDv1 once a querier of that older version has
//! been heard, until [robustness] query intervals and a response interval have gone by with none, as
//! RFC 3376 §7.2.1 and RFC 3810 §8.2.1 say. With `v3` off, IGMP is version 2 always, as Zephyr's is unless
//! `NET_IPV4_IGMPV3`; with `mld_v1` off an MLDv1 query is ignored, as with Zephyr's `NET_IPV6_MLD_V1_COMPAT`
//! off. IGMPv1's queriers are answered as version 2's, and a version 1 report is never sent.
//!
//! **Not here.** Report suppression (an IGMPv2 host that hears another's report keeps quiet), source lists
//! and their queries, and the solicited-node groups of IPv6's own addresses in anything but an answer to a
//! general query: they're heard without being joined, and reported only when asked.
//!
//! [robustness]: https://www.rfc-editor.org/rfc/rfc3376#section-8.1

use super::checksum;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Everyone on the link, which is never reported.
pub const ALL_SYSTEMS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 1);
/// Where IGMPv2's leaves go.
pub const ALL_ROUTERS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 2);
/// Where IGMPv3's reports go.
pub const IGMPV3_ROUTERS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 22);
/// Every IPv6 node on the link, which is never reported.
pub const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
/// Where MLDv1's done messages go.
pub const ALL_ROUTERS_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 2);
/// Where MLDv2's reports go.
pub const MLDV2_ROUTERS: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x16);

pub const PROTO_IGMP: u8 = 2;
pub const IGMP_QUERY: u8 = 0x11;
pub const IGMPV2_REPORT: u8 = 0x16;
pub const IGMPV2_LEAVE: u8 = 0x17;
pub const IGMPV3_REPORT: u8 = 0x22;
pub const MLD_QUERY: u8 = 130;
pub const MLDV1_REPORT: u8 = 131;
pub const MLDV1_DONE: u8 = 132;
pub const MLDV2_REPORT: u8 = 143;
/// Group record types: RFC 3376 §4.2.12, the same numbers in RFC 3810 §5.2.12.
pub const MODE_IS_EXCLUDE: u8 = 2;
pub const CHANGE_TO_INCLUDE: u8 = 3;
pub const CHANGE_TO_EXCLUDE: u8 = 4;

/// IGMP and MLD's messages: the Router Alert option in front, and a hop limit of 1.
pub const HOP_LIMIT: u8 = 1;
/// IPv4's Router Alert option, RFC 2113: everything after the header in an IGMP packet's 24 bytes of it.
pub const IPV4_ROUTER_ALERT: [u8; 4] = [0x94, 0x04, 0, 0];
/// A hop-by-hop header with RFC 2711's Router Alert for MLD and two bytes of padding, in front of ICMPv6.
pub const IPV6_ROUTER_ALERT: [u8; 8] = [58, 0, 0x05, 0x02, 0, 0, 0x01, 0];

/// The Query Interval and Query Response Interval both RFCs default to, in milliseconds.
const QUERY_INTERVAL_MS: u64 = 125_000;
const QUERY_RESPONSE_INTERVAL_MS: u64 = 10_000;
/// How far apart a join's or a leave's repeated reports are at most: the Unsolicited Report Interval, 1 s in
/// IGMPv3 and MLDv2.
const UNSOLICITED_INTERVAL_MS: u64 = 1000;

/// Why a group can't be joined or left.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GroupError {
    /// That's not a multicast address.
    NotMulticast,
    /// Every slot's in use.
    Full,
    /// Nothing had joined it.
    NotMember,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Group {
    address: IpAddr,
    /// How many have asked for it. Zero for one that's been left and still has its leaving to tell.
    users: u16,
    /// State-change reports still to go: a join's while `users` is nonzero, and a leave's after.
    changes_left: u8,
    next_change: u64,
    /// A query has asked about it, and it's to be answered by then.
    answer_at: Option<u64>,
}

const FREE: Group = Group {
    address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    users: 0,
    changes_left: 0,
    next_change: 0,
    answer_at: None,
};

impl Group {
    fn in_use(&self) -> bool {
        self.users > 0 || self.changes_left > 0
    }

    fn heard(&self) -> bool {
        self.users > 0
    }
}

/// What each version of IP's membership is set up to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Whether IGMP is spoken at all: without it groups are heard but never reported.
    pub igmp: bool,
    /// IGMPv3, rather than version 2 always.
    pub igmp_v3: bool,
    pub igmp_robustness: u8,
    /// Whether MLD is spoken at all.
    pub mld: bool,
    /// Whether an MLDv1 querier is answered in version 1, or ignored.
    pub mld_v1: bool,
    pub mld_robustness: u8,
}

/// A query, as [`parse_igmp_query`] and [`parse_mld_query`] find it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    /// The group asked about, or none for all of them.
    pub group: Option<IpAddr>,
    /// The longest it can take to answer, in milliseconds.
    pub max_response_ms: u64,
    /// From a querier of the older version: IGMPv1 or v2, or MLDv1.
    pub old: bool,
}

/// A message [`Memberships::next`] has written, for the stack to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub dst: IpAddr,
    /// Of what's been written: the IGMP message with its checksum, or the ICMPv6 one without, as that needs
    /// the source address, which the stack picks.
    pub length: usize,
}

/// One interface's groups, at most `N`, and what's known of its queriers.
#[derive(Clone, Copy, Debug)]
pub struct Memberships<const N: usize> {
    groups: [Group; N],
    /// Until when an older version's querier is believed to be there.
    igmp_old_until: u64,
    mld_old_until: u64,
    /// A general query is to be answered by then.
    igmp_general_at: Option<u64>,
    mld_general_at: Option<u64>,
}

impl<const N: usize> Default for Memberships<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a group is one that's never reported: all systems or all nodes, and IPv6's reserved scopes.
fn unreported(group: IpAddr) -> bool {
    match group {
        IpAddr::V4(group) => group == ALL_SYSTEMS,
        IpAddr::V6(group) => group == ALL_NODES || group.octets()[1] & 0x0f <= 1,
    }
}

impl<const N: usize> Memberships<N> {
    pub const fn new() -> Self {
        Self {
            groups: [FREE; N],
            igmp_old_until: 0,
            mld_old_until: 0,
            igmp_general_at: None,
            mld_general_at: None,
        }
    }

    fn find(&self, group: IpAddr) -> Option<usize> {
        self.groups.iter().position(|g| g.in_use() && g.address == group)
    }

    /// Joins a group, or counts one more user of it. Says whether it's newly joined. All systems and all nodes
    /// are heard anyway and never take a slot.
    pub fn join(&mut self, group: IpAddr, now: u64, robustness: u8) -> Result<bool, GroupError> {
        if !group.is_multicast() {
            return Err(GroupError::NotMulticast);
        }
        if group == IpAddr::V4(ALL_SYSTEMS) || group == IpAddr::V6(ALL_NODES) {
            return Ok(false);
        }
        if let Some(index) = self.find(group) {
            let entry = &mut self.groups[index];
            let fresh = entry.users == 0;
            entry.users = entry.users.saturating_add(1);
            if fresh {
                // Back before its leaving was all told: that's now a join again.
                entry.changes_left = robustness;
                entry.next_change = now;
            }
            return Ok(fresh);
        }
        let slot = self.groups.iter().position(|g| !g.in_use()).ok_or(GroupError::Full)?;
        self.groups[slot] = Group {
            address: group,
            users: 1,
            changes_left: if unreported(group) { 0 } else { robustness },
            next_change: now,
            answer_at: None,
        };
        Ok(true)
    }

    /// One user fewer of a group. Says whether that was the last, which has the leave told.
    pub fn leave(&mut self, group: IpAddr, now: u64, robustness: u8) -> Result<bool, GroupError> {
        if group == IpAddr::V4(ALL_SYSTEMS) || group == IpAddr::V6(ALL_NODES) {
            return Ok(false);
        }
        let index = self
            .find(group)
            .filter(|&i| self.groups[i].users > 0)
            .ok_or(GroupError::NotMember)?;
        let entry = &mut self.groups[index];
        entry.users -= 1;
        if entry.users > 0 {
            return Ok(false);
        }
        entry.answer_at = None;
        entry.changes_left = if unreported(group) { 0 } else { robustness };
        entry.next_change = now;
        Ok(true)
    }

    /// Whether frames to this group are to be taken.
    pub fn hears(&self, group: IpAddr) -> bool {
        self.groups.iter().any(|g| g.heard() && g.address == group)
    }

    /// Each group heard, of both versions.
    pub fn heard(&self) -> impl Iterator<Item = IpAddr> + '_ {
        self.groups.iter().filter(|g| g.heard()).map(|g| g.address)
    }

    /// Whether IGMP is in version 2 now, an older querier having been heard, or version 3 being off.
    pub fn igmp_old(&self, now: u64, settings: &Settings) -> bool {
        !settings.igmp_v3 || now < self.igmp_old_until
    }

    pub fn mld_old(&self, now: u64) -> bool {
        now < self.mld_old_until
    }

    /// Takes a query in: IGMP's, or with `v6` MLD's. `random` is any number, from which a delay is picked
    /// within what it allows.
    pub fn query(&mut self, query: Query, v6: bool, now: u64, random: u64, settings: &Settings) {
        let (enabled, robustness) = if v6 {
            (settings.mld, settings.mld_robustness)
        } else {
            (settings.igmp, settings.igmp_robustness)
        };
        if !enabled {
            return;
        }
        if query.old {
            if v6 && !settings.mld_v1 {
                return;
            }
            let until = now + u64::from(robustness.max(1)) * QUERY_INTERVAL_MS + QUERY_RESPONSE_INTERVAL_MS;
            if v6 {
                self.mld_old_until = until;
            } else {
                self.igmp_old_until = until;
            }
        }
        let at = now + random % query.max_response_ms.max(1);
        let sooner = |current: Option<u64>| Some(current.map_or(at, |c| c.min(at)));
        match query.group {
            None => {
                if v6 {
                    self.mld_general_at = sooner(self.mld_general_at);
                } else {
                    self.igmp_general_at = sooner(self.igmp_general_at);
                }
            }
            Some(group) => {
                if let Some(index) = self.find(group).filter(|&i| self.groups[i].heard()) {
                    let entry = &mut self.groups[index];
                    entry.answer_at = sooner(entry.answer_at);
                }
            }
        }
    }

    /// When something's next due, if anything is.
    pub fn next_deadline(&self, settings: &Settings) -> Option<u64> {
        let reported = |address: IpAddr| match address {
            IpAddr::V4(_) => settings.igmp,
            IpAddr::V6(_) => settings.mld,
        };
        let groups = self.groups.iter().filter(|g| reported(g.address)).flat_map(|g| {
            let change = (g.changes_left > 0).then_some(g.next_change);
            [change, g.answer_at]
        });
        let generals = [
            self.igmp_general_at.filter(|_| settings.igmp),
            self.mld_general_at.filter(|_| settings.mld),
        ];
        groups.chain(generals).flatten().min()
    }

    /// Writes the next message that's due by `now` into `out`, if one is, and says where it goes. `extra_v6`
    /// are groups heard without being joined, which go in an answer to MLD's general query: the solicited-node
    /// groups of the interface's addresses. `random` is any number, for when a repeated report goes next.
    pub fn next(
        &mut self,
        now: u64,
        random: u64,
        settings: &Settings,
        extra_v6: &[Ipv6Addr],
        out: &mut [u8],
    ) -> Option<Outgoing> {
        let igmp_old = self.igmp_old(now, settings);
        let mld_old = self.mld_old(now);
        // A general query's answer is each group's, then: all at once in the newer versions, one by one in the
        // older.
        if settings.igmp && self.igmp_general_at.is_some_and(|at| at <= now) {
            self.igmp_general_at = None;
            self.answer_all(false, now);
        }
        let mut general_v6 = false;
        if settings.mld && self.mld_general_at.is_some_and(|at| at <= now) {
            self.mld_general_at = None;
            self.answer_all(true, now);
            general_v6 = !mld_old;
        }
        // State changes first.
        for index in 0..N {
            let group = self.groups[index];
            let enabled = match group.address {
                IpAddr::V4(_) => settings.igmp,
                IpAddr::V6(_) => settings.mld,
            };
            if group.changes_left == 0 || group.next_change > now || !enabled {
                continue;
            }
            let entry = &mut self.groups[index];
            entry.changes_left -= 1;
            entry.next_change = now + 1 + random % UNSOLICITED_INTERVAL_MS;
            let joining = entry.users > 0;
            if !joining && entry.changes_left == 0 {
                *entry = FREE;
            }
            let record = if joining { CHANGE_TO_EXCLUDE } else { CHANGE_TO_INCLUDE };
            return Some(match group.address {
                IpAddr::V4(address) if igmp_old => {
                    if joining {
                        write_igmpv2(out, IGMPV2_REPORT, address, address)
                    } else {
                        write_igmpv2(out, IGMPV2_LEAVE, address, ALL_ROUTERS)
                    }
                }
                IpAddr::V4(address) => write_igmpv3_report(out, record, core::iter::once(address)),
                IpAddr::V6(address) if mld_old => {
                    if joining {
                        write_mldv1(out, MLDV1_REPORT, address, address)
                    } else {
                        write_mldv1(out, MLDV1_DONE, address, ALL_ROUTERS_V6)
                    }
                }
                IpAddr::V6(address) => write_mldv2_report(out, record, core::iter::once(address)),
            });
        }
        // Then answers.
        let due =
            |g: &Group, v6: bool| g.heard() && g.address.is_ipv6() == v6 && g.answer_at.is_some_and(|at| at <= now);
        for v6 in [false, true] {
            let (enabled, old) = if v6 {
                (settings.mld, mld_old)
            } else {
                (settings.igmp, igmp_old)
            };
            if !enabled {
                continue;
            }
            let extra: &[Ipv6Addr] = if v6 && general_v6 { extra_v6 } else { &[] };
            if !self.groups.iter().any(|g| due(g, v6)) && extra.is_empty() {
                continue;
            }
            if old {
                let index = self.groups.iter().position(|g| due(g, v6))?;
                self.groups[index].answer_at = None;
                return Some(match self.groups[index].address {
                    IpAddr::V4(address) => write_igmpv2(out, IGMPV2_REPORT, address, address),
                    IpAddr::V6(address) => write_mldv1(out, MLDV1_REPORT, address, address),
                });
            }
            let groups = self.groups;
            let answering = groups.iter().filter(|g| due(g, v6)).map(|g| g.address);
            for group in &mut self.groups {
                if due(group, v6) {
                    group.answer_at = None;
                }
            }
            return Some(if v6 {
                let joined = answering.filter_map(|address| match address {
                    IpAddr::V6(address) => Some(address),
                    IpAddr::V4(_) => None,
                });
                let mut seen = [Ipv6Addr::UNSPECIFIED; 8];
                let mut extras = 0;
                for &address in extra {
                    if extras < seen.len() && !seen[..extras].contains(&address) && !self.hears(IpAddr::V6(address)) {
                        seen[extras] = address;
                        extras += 1;
                    }
                }
                write_mldv2_report(out, MODE_IS_EXCLUDE, joined.chain(seen[..extras].iter().copied()))
            } else {
                write_igmpv3_report(
                    out,
                    MODE_IS_EXCLUDE,
                    answering.filter_map(|address| match address {
                        IpAddr::V4(address) => Some(address),
                        IpAddr::V6(_) => None,
                    }),
                )
            });
        }
        None
    }

    fn answer_all(&mut self, v6: bool, now: u64) {
        for group in &mut self.groups {
            if group.heard() && group.address.is_ipv6() == v6 && !unreported(group.address) {
                group.answer_at = Some(group.answer_at.map_or(now, |at| at.min(now)));
            }
        }
    }
}

fn write_igmpv2(out: &mut [u8], kind: u8, group: Ipv4Addr, dst: Ipv4Addr) -> Outgoing {
    out[0] = kind;
    out[1] = 0;
    out[2..4].fill(0);
    out[4..8].copy_from_slice(&group.octets());
    let sum = checksum::of(&out[..8]);
    out[2..4].copy_from_slice(&sum.to_be_bytes());
    Outgoing {
        dst: IpAddr::V4(dst),
        length: 8,
    }
}

fn write_igmpv3_report(out: &mut [u8], record: u8, groups: impl Iterator<Item = Ipv4Addr>) -> Outgoing {
    out[..8].copy_from_slice(&[IGMPV3_REPORT, 0, 0, 0, 0, 0, 0, 0]);
    let mut count = 0u16;
    let mut at = 8;
    for group in groups {
        if at + 8 > out.len() {
            break;
        }
        out[at..at + 4].copy_from_slice(&[record, 0, 0, 0]);
        out[at + 4..at + 8].copy_from_slice(&group.octets());
        at += 8;
        count += 1;
    }
    out[6..8].copy_from_slice(&count.to_be_bytes());
    let sum = checksum::of(&out[..at]);
    out[2..4].copy_from_slice(&sum.to_be_bytes());
    Outgoing {
        dst: IpAddr::V4(IGMPV3_ROUTERS),
        length: at,
    }
}

fn write_mldv1(out: &mut [u8], kind: u8, group: Ipv6Addr, dst: Ipv6Addr) -> Outgoing {
    out[..8].copy_from_slice(&[kind, 0, 0, 0, 0, 0, 0, 0]);
    out[8..24].copy_from_slice(&group.octets());
    Outgoing {
        dst: IpAddr::V6(dst),
        length: 24,
    }
}

fn write_mldv2_report(out: &mut [u8], record: u8, groups: impl Iterator<Item = Ipv6Addr>) -> Outgoing {
    out[..8].copy_from_slice(&[MLDV2_REPORT, 0, 0, 0, 0, 0, 0, 0]);
    let mut count = 0u16;
    let mut at = 8;
    for group in groups {
        if at + 20 > out.len() {
            break;
        }
        out[at..at + 4].copy_from_slice(&[record, 0, 0, 0]);
        out[at + 4..at + 20].copy_from_slice(&group.octets());
        at += 20;
        count += 1;
    }
    out[6..8].copy_from_slice(&count.to_be_bytes());
    Outgoing {
        dst: IpAddr::V6(MLDV2_ROUTERS),
        length: at,
    }
}

/// IGMPv3's and MLDv2's Max Resp Code: below the threshold it's the value, and above, a mantissa and an
/// exponent. `mantissa_bits` is 4 for IGMP and 12 for MLD.
fn max_response(code: u64, mantissa_bits: u32) -> u64 {
    let threshold = 1u64 << (mantissa_bits + 3);
    if code < threshold {
        return code;
    }
    let mantissa = code & ((1 << mantissa_bits) - 1);
    let exponent = (code >> mantissa_bits) & 7;
    (mantissa | 1 << mantissa_bits) << (exponent + 3)
}

/// An IGMP query, from the IGMP message, sent to `dst`, if it's a valid one. A general query goes to all
/// systems; one about a group, to that group.
pub fn parse_igmp_query(message: &[u8], dst: Ipv4Addr) -> Option<Query> {
    if message.len() < 8 || checksum::of(message) != 0 || message[0] != IGMP_QUERY {
        return None;
    }
    let group = Ipv4Addr::new(message[4], message[5], message[6], message[7]);
    let code = u64::from(message[1]);
    let (old, tenths) = match message.len() {
        // IGMPv1's has no time in it, and RFC 2236 says it means 10 s.
        8 if code == 0 => (true, 100),
        8 => (true, code),
        9..=11 => return None,
        _ => (false, max_response(code, 4)),
    };
    let group = if group.is_unspecified() {
        if dst != ALL_SYSTEMS {
            return None;
        }
        None
    } else {
        if !group.is_multicast() || dst != group {
            return None;
        }
        Some(IpAddr::V4(group))
    };
    Some(Query {
        group,
        max_response_ms: tenths * 100,
        old,
    })
}

/// An MLD query, from the ICMPv6 message, already checked, from `src` to `dst` with `hop_limit`: RFC 3810
/// §5.1.14 wants it from a link-local address, and a hop limit of 1.
pub fn parse_mld_query(message: &[u8], src: Ipv6Addr, dst: Ipv6Addr, hop_limit: u8) -> Option<Query> {
    if message.len() < 24 || message[0] != MLD_QUERY || !src.is_unicast_link_local() || hop_limit != HOP_LIMIT {
        return None;
    }
    let code = u64::from(u16::from_be_bytes([message[4], message[5]]));
    let (old, ms) = match message.len() {
        24 => (true, code),
        25..=27 => return None,
        _ => (false, max_response(code, 12)),
    };
    let octets: [u8; 16] = message[8..24].try_into().ok()?;
    let group = Ipv6Addr::from(octets);
    let group = if group.is_unspecified() {
        if dst != ALL_NODES {
            return None;
        }
        None
    } else {
        if !group.is_multicast() || dst != group {
            return None;
        }
        Some(IpAddr::V6(group))
    };
    Some(Query {
        group,
        max_response_ms: ms,
        old,
    })
}

#[cfg(test)]
mod tests;
