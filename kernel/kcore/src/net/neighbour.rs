//! Who has which address on the link: the table behind both ARP and IPv6's neighbour discovery.
//!
//! An entry only comes to exist when this end asks about an address, or someone asks about one of this
//! end's, so nobody can fill it just by sending. Who gets thrown out for a new one, if it's full, is the
//! entry that has been least recently heard from, with those being asked about kept to last.

/// How long an answer is believed for, before asking again. Zephyr's IPv6 table has more states than
/// this one, which has only "known", and "being asked".
pub const REACHABLE_MS: u64 = 60_000;
/// How long to wait for an answer, before asking again.
pub const RETRY_MS: u64 = 1000;
/// How many times to ask before saying there's nobody there.
pub const MAX_TRIES: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Free,
    /// Asked this many times, and last at this time.
    Asking {
        tries: u8,
        last: u64,
    },
    /// Believed until this time.
    Known {
        mac: [u8; 6],
        until: u64,
    },
}

#[derive(Clone, Copy, Debug)]
struct Entry<A> {
    address: A,
    state: State,
    touched: u64,
}

/// What a look at the table says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// Here's where it is.
    Found([u8; 6]),
    /// It's not known. Send a question, as it's time for one.
    Ask,
    /// It's not known, and has been asked about recently.
    Wait,
    /// Asked about as many times as it gets, with no answer.
    Unreachable,
}

/// The table, for `N` addresses of the type `A`, with `empty` as what's in the slots with none.
#[derive(Clone, Copy, Debug)]
pub struct NeighbourTable<A, const N: usize> {
    entries: [Entry<A>; N],
}

impl<A: Copy + Eq, const N: usize> NeighbourTable<A, N> {
    pub const fn new(empty: A) -> Self {
        Self {
            entries: [Entry {
                address: empty,
                state: State::Free,
                touched: 0,
            }; N],
        }
    }

    fn find(&self, address: A) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.state != State::Free && e.address == address)
    }

    /// The slot to use for a new address: a free one, or the one that's been quiet longest.
    fn victim(&self) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        for (index, entry) in self.entries.iter().enumerate() {
            match entry.state {
                State::Free => return Some(index),
                State::Known { .. } => {
                    if best.is_none_or(|(_, touched)| entry.touched < touched) {
                        best = Some((index, entry.touched));
                    }
                }
                State::Asking { .. } => {}
            }
        }
        // Everything's being asked about: then the oldest of those goes.
        if best.is_none() {
            for (index, entry) in self.entries.iter().enumerate() {
                if best.is_none_or(|(_, touched)| entry.touched < touched) {
                    best = Some((index, entry.touched));
                }
            }
        }
        best.map(|(index, _)| index)
    }

    /// Where an address is, for sending to it. Starts asking if nobody knows.
    pub fn lookup(&mut self, address: A, now: u64) -> Lookup {
        let Some(index) = self.find(address) else {
            let Some(index) = self.victim() else {
                return Lookup::Unreachable;
            };
            self.entries[index] = Entry {
                address,
                state: State::Asking { tries: 1, last: now },
                touched: now,
            };
            return Lookup::Ask;
        };
        let entry = &mut self.entries[index];
        match entry.state {
            State::Known { mac, until } if now < until => Lookup::Found(mac),
            State::Known { .. } => {
                entry.state = State::Asking { tries: 1, last: now };
                entry.touched = now;
                Lookup::Ask
            }
            State::Asking { tries, last } => {
                if now.saturating_sub(last) < RETRY_MS {
                    Lookup::Wait
                } else if tries >= MAX_TRIES {
                    // The next to ask starts again, and whoever's waiting hears of this one.
                    entry.state = State::Free;
                    Lookup::Unreachable
                } else {
                    entry.state = State::Asking {
                        tries: tries + 1,
                        last: now,
                    };
                    Lookup::Ask
                }
            }
            State::Free => Lookup::Wait,
        }
    }

    /// Says where an address is, from a question that was about this end or an answer to it.
    pub fn learn(&mut self, address: A, mac: [u8; 6], now: u64) {
        let Some(index) = self.find(address).or_else(|| self.victim()) else {
            return;
        };
        self.entries[index] = Entry {
            address,
            state: State::Known {
                mac,
                until: now + REACHABLE_MS,
            },
            touched: now,
        };
    }

    /// The same for what's heard in passing, which only counts for addresses already in the table.
    pub fn update(&mut self, address: A, mac: [u8; 6], now: u64) {
        if self.find(address).is_some() {
            self.learn(address, mac, now);
        }
    }

    /// What's there with no side effects, for looking at.
    pub fn peek(&self, address: A) -> Option<[u8; 6]> {
        match self.entries[self.find(address)?].state {
            State::Known { mac, .. } => Some(mac),
            _ => None,
        }
    }

    pub fn forget(&mut self, address: A) {
        if let Some(index) = self.find(address) {
            self.entries[index].state = State::Free;
        }
    }

    /// Forgets everything whose address doesn't pass, as when an interface goes.
    pub fn retain(&mut self, keep: impl Fn(A) -> bool) {
        for entry in &mut self.entries {
            if entry.state != State::Free && !keep(entry.address) {
                entry.state = State::Free;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    type Table = NeighbourTable<u32, 3>;
    const MAC: [u8; 6] = [1, 2, 3, 4, 5, 6];
    const OTHER: [u8; 6] = [9, 9, 9, 9, 9, 9];

    #[test]
    fn asking_is_paced_and_gives_up() {
        let mut table = Table::new(0);
        assert_eq!(table.lookup(1, 0), Lookup::Ask);
        assert_eq!(table.lookup(1, RETRY_MS - 1), Lookup::Wait);
        assert_eq!(table.lookup(1, RETRY_MS), Lookup::Ask);
        assert_eq!(table.lookup(1, 2 * RETRY_MS), Lookup::Ask);
        assert_eq!(table.lookup(1, 3 * RETRY_MS - 1), Lookup::Wait);
        assert_eq!(table.lookup(1, 3 * RETRY_MS), Lookup::Unreachable);
        // And it starts again for whoever's next.
        assert_eq!(table.lookup(1, 3 * RETRY_MS), Lookup::Ask);
    }

    #[test]
    fn an_answer_is_believed_until_it_gets_old() {
        let mut table = Table::new(0);
        assert_eq!(table.lookup(1, 0), Lookup::Ask);
        table.update(1, MAC, 100);
        assert_eq!(table.lookup(1, 100), Lookup::Found(MAC));
        assert_eq!(table.lookup(1, 100 + REACHABLE_MS - 1), Lookup::Found(MAC));
        assert_eq!(table.lookup(1, 100 + REACHABLE_MS), Lookup::Ask);
    }

    #[test]
    fn what_passes_by_doesnt_make_an_entry_but_does_update_one() {
        let mut table = Table::new(0);
        table.update(1, MAC, 0);
        assert_eq!(table.peek(1), None);
        table.learn(1, MAC, 0);
        table.update(1, OTHER, 1);
        assert_eq!(table.peek(1), Some(OTHER));
    }

    #[test]
    fn someone_sending_nonsense_cant_push_out_what_is_being_asked_about() {
        let mut table = Table::new(0);
        assert_eq!(table.lookup(1, 0), Lookup::Ask);
        table.learn(2, MAC, 1);
        table.learn(3, MAC, 2);
        // Pushing out the older of those that are known, rather than the question.
        table.learn(4, MAC, 3);
        assert_eq!(table.peek(2), None);
        assert_eq!(table.lookup(1, 4), Lookup::Wait);
        table.learn(5, MAC, 5);
        assert_eq!(table.lookup(1, 6), Lookup::Wait);
    }

    #[test]
    fn with_all_slots_being_asked_about_the_oldest_goes() {
        let mut table = Table::new(0);
        for address in 1..=3 {
            assert_eq!(table.lookup(address, u64::from(address)), Lookup::Ask);
        }
        assert_eq!(table.lookup(4, 10), Lookup::Ask);
        assert_eq!(table.lookup(1, 11), Lookup::Ask, "it's gone, so it starts again");
    }

    #[test]
    fn forgetting_works_one_at_a_time_and_by_rule() {
        let mut table = Table::new(0);
        table.learn(1, MAC, 0);
        table.learn(2, MAC, 0);
        table.learn(3, MAC, 0);
        table.forget(1);
        assert_eq!(table.peek(1), None);
        table.retain(|a| a == 2);
        assert_eq!(table.peek(2), Some(MAC));
        assert_eq!(table.peek(3), None);
    }

    #[test]
    fn an_empty_table_says_so_rather_than_panicking() {
        let mut table = NeighbourTable::<u32, 0>::new(0);
        assert_eq!(table.lookup(1, 0), Lookup::Unreachable);
        table.learn(1, MAC, 0);
        assert_eq!(table.peek(1), None);
    }

    #[test]
    fn it_agrees_with_a_map_while_nothing_needs_to_go() {
        let mut rng = Rng::new(3);
        for _ in 0..200 {
            let mut table = NeighbourTable::<u32, 16>::new(0);
            let mut reference = std::collections::HashMap::new();
            let mut now = 0;
            for _ in 0..200 {
                now += rng.below(5);
                let address = rng.below(16) as u32;
                let mac = [rng.next() as u8; 6];
                match rng.below(3) {
                    0 => {
                        table.learn(address, mac, now);
                        reference.insert(address, mac);
                    }
                    1 => {
                        table.update(address, mac, now);
                        if reference.contains_key(&address) {
                            reference.insert(address, mac);
                        }
                    }
                    _ => {
                        table.forget(address);
                        reference.remove(&address);
                    }
                }
                for address in 0..16 {
                    assert_eq!(table.peek(address), reference.get(&address).copied());
                }
            }
        }
    }
}
