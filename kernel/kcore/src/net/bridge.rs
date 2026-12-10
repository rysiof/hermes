//! An Ethernet bridge's forwarding database, after Zephyr's `bridge_fdb.c`: which port each Ethernet address
//! was last heard on, so that a frame to it goes out of that port alone rather than all of them.
//!
//! An address is learned from the source of each frame a port takes in, and forgotten after
//! `NET_ETHERNET_BRIDGE_FDB_AGEING_TIME` with nothing from it. When the table is full nothing more is
//! learned, as in Zephyr, and frames to what isn't known are flooded. Group addresses are never learned.

/// One learned address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Entry {
    mac: [u8; 6],
    port: u8,
    until: u64,
}

/// `N` addresses.
#[derive(Clone, Copy, Debug)]
pub struct Fdb<const N: usize> {
    entries: [Option<Entry>; N],
}

impl<const N: usize> Fdb<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }

    /// Notes that `mac` was heard on `port`, for `ageing` milliseconds from `now`. A port it was on before
    /// is forgotten: it's moved.
    pub fn learn(&mut self, mac: [u8; 6], port: u8, now: u64, ageing: u64) {
        if mac[0] & 1 != 0 {
            return;
        }
        let until = now.saturating_add(ageing);
        let slot = self
            .entries
            .iter()
            .position(|e| e.is_some_and(|e| e.mac == mac))
            .or_else(|| self.entries.iter().position(|e| e.is_none_or(|e| e.until <= now)));
        if let Some(slot) = slot {
            self.entries[slot] = Some(Entry { mac, port, until });
        }
    }

    /// The port `mac` was last heard on, if that's not too long ago.
    pub fn lookup(&self, mac: [u8; 6], now: u64) -> Option<u8> {
        self.entries
            .iter()
            .flatten()
            .find(|e| e.mac == mac && e.until > now)
            .map(|e| e.port)
    }

    /// Forgets everything heard on a port, as it's left the bridge.
    pub fn forget(&mut self, port: u8) {
        for entry in &mut self.entries {
            if entry.is_some_and(|e| e.port == port) {
                *entry = None;
            }
        }
    }

    /// How many addresses are known.
    pub fn len(&self, now: u64) -> usize {
        self.entries.iter().flatten().filter(|e| e.until > now).count()
    }

    pub fn is_empty(&self, now: u64) -> bool {
        self.len(now) == 0
    }
}

impl<const N: usize> Default for Fdb<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: [u8; 6] = [2, 0, 0, 0, 0, 0xa];
    const B: [u8; 6] = [2, 0, 0, 0, 0, 0xb];
    const C: [u8; 6] = [2, 0, 0, 0, 0, 0xc];

    #[test]
    fn an_address_is_where_it_was_last_heard_until_it_ages() {
        let mut fdb = Fdb::<4>::new();
        fdb.learn(A, 0, 0, 1000);
        assert_eq!(fdb.lookup(A, 999), Some(0));
        fdb.learn(A, 1, 500, 1000);
        assert_eq!(fdb.lookup(A, 999), Some(1), "it moved");
        assert_eq!(fdb.len(999), 1);
        assert_eq!(fdb.lookup(A, 1500), None, "and aged");
        fdb.learn([0xff; 6], 0, 0, 1000);
        fdb.learn([0x33, 0x33, 0, 0, 0, 1], 0, 0, 1000);
        assert!(fdb.is_empty(1500), "groups are never learned");
    }

    #[test]
    fn a_full_table_learns_nothing_more_until_something_ages() {
        let mut fdb = Fdb::<2>::new();
        fdb.learn(A, 0, 0, 1000);
        fdb.learn(B, 1, 0, 1000);
        fdb.learn(C, 1, 10, 1000);
        assert_eq!(fdb.lookup(C, 10), None);
        assert_eq!(fdb.lookup(A, 10), Some(0));
        fdb.learn(C, 1, 1000, 1000);
        assert_eq!(fdb.lookup(C, 1000), Some(1));
        fdb.forget(1);
        assert_eq!(fdb.lookup(C, 1000), None);
    }
}
