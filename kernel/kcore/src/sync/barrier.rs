//! Counting for a barrier: who arrived, and which round they arrived in.

/// What became of a thread arriving at the barrier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arrival {
    /// It's the last of the round, and everyone waiting can go. A new round has started.
    Last,
    /// It has to wait. Keep the round, in case the wait doesn't last.
    Wait { round: u32 },
}

/// What a thread that gave up waiting finds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Abandon {
    /// It's no longer counted, and the round carries on without it.
    Left,
    /// The round finished first, with this thread counted among those who met.
    RoundFinished,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BarrierCount {
    parties: u32,
    arrived: u32,
    round: u32,
}

impl BarrierCount {
    /// A barrier for `parties` threads. Fewer than one couldn't ever open.
    pub const fn new(parties: u32) -> Self {
        assert!(parties > 0, "a barrier needs at least one thread");
        Self {
            parties,
            arrived: 0,
            round: 0,
        }
    }

    pub const fn parties(&self) -> u32 {
        self.parties
    }

    pub const fn arrived(&self) -> u32 {
        self.arrived
    }

    pub fn arrive(&mut self) -> Arrival {
        self.arrived += 1;
        if self.arrived == self.parties {
            self.arrived = 0;
            self.round = self.round.wrapping_add(1);
            Arrival::Last
        } else {
            Arrival::Wait { round: self.round }
        }
    }

    /// A thread's wait from `round` ended without the barrier waking it. If the round has since
    /// finished, its timeout and the last arrival raced, and it did meet the others: it stays
    /// counted, and must not be taken away from the new round.
    pub fn abandon(&mut self, round: u32) -> Abandon {
        if round == self.round {
            self.arrived -= 1;
            Abandon::Left
        } else {
            Abandon::RoundFinished
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    #[test]
    fn the_last_arrival_opens_it_and_starts_again() {
        let mut barrier = BarrierCount::new(3);
        for round in 0..3 {
            assert_eq!(barrier.arrive(), Arrival::Wait { round });
            assert_eq!(barrier.arrive(), Arrival::Wait { round });
            assert_eq!(barrier.arrive(), Arrival::Last);
            assert_eq!(barrier.arrived(), 0);
        }
    }

    #[test]
    fn one_party_never_waits() {
        let mut barrier = BarrierCount::new(1);
        assert_eq!(barrier.arrive(), Arrival::Last);
        assert_eq!(barrier.arrive(), Arrival::Last);
    }

    #[test]
    fn leaving_means_one_more_is_needed() {
        let mut barrier = BarrierCount::new(2);
        let Arrival::Wait { round } = barrier.arrive() else {
            panic!("the first of two has to wait");
        };
        assert_eq!(barrier.abandon(round), Abandon::Left);
        assert!(matches!(barrier.arrive(), Arrival::Wait { .. }));
    }

    #[test]
    fn a_timeout_after_the_round_ended_leaves_the_next_round_alone() {
        let mut barrier = BarrierCount::new(2);
        let Arrival::Wait { round } = barrier.arrive() else {
            panic!("the first of two has to wait");
        };
        assert_eq!(barrier.arrive(), Arrival::Last);
        let Arrival::Wait { .. } = barrier.arrive() else {
            panic!("a new round");
        };
        assert_eq!(barrier.abandon(round), Abandon::RoundFinished);
        assert_eq!(barrier.arrived(), 1);
        assert_eq!(barrier.arrive(), Arrival::Last);
    }

    #[test]
    fn matches_a_list_of_waiters_under_random_operations() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let parties = 1 + rng.below(5) as u32;
            let mut barrier = BarrierCount::new(parties);
            // The model holds the round each waiter joined, for those who haven't been released,
            // and the rounds of those who were released but haven't noticed yet.
            let mut waiting: Vec<u32> = Vec::new();
            let mut released: Vec<u32> = Vec::new();
            let mut model_round = 0u32;
            for _ in 0..2000 {
                match rng.below(3) {
                    0 | 1 => match barrier.arrive() {
                        Arrival::Last => {
                            assert_eq!(waiting.len() as u32, parties - 1);
                            released.append(&mut waiting);
                            model_round += 1;
                        }
                        Arrival::Wait { round } => {
                            assert_eq!(round, model_round);
                            waiting.push(round);
                            assert!((waiting.len() as u32) < parties);
                        }
                    },
                    _ => {
                        // Either a current waiter times out, or a released one notices late.
                        if rng.below(2) == 0 && !waiting.is_empty() {
                            let round = waiting.remove(rng.below(waiting.len() as u64) as usize);
                            assert_eq!(barrier.abandon(round), Abandon::Left);
                        } else if !released.is_empty() {
                            let round = released.remove(rng.below(released.len() as u64) as usize);
                            assert_eq!(barrier.abandon(round), Abandon::RoundFinished);
                        }
                    }
                }
                assert_eq!(barrier.arrived() as usize, waiting.len());
            }
        }
    }
}
