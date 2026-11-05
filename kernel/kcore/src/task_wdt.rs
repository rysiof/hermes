//! The books of the task watchdog: software channels, each of which its thread has to feed in time,
//! all brought down to one timer and one hardware watchdog by the kernel.
//!
//! A channel that's missed its time goes quiet until it's fed or deleted, so that it can't fire over
//! and over, and so that the others are still looked after. Zephyr's stops there altogether, as its
//! timer isn't restarted until the next feed from any channel. While a channel is in that state the
//! hardware watchdog goes hungry, so if the callback does nothing about it the machine still resets.
//!
//! A handle has a generation in it, as a thread can outlive its channel. Otherwise a thread feeding a
//! deleted channel would be keeping alive whoever got its slot next.

/// A channel, for as long as it's not been deleted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Channel {
    index: u16,
    generation: u16,
}

impl Channel {
    /// Its slot's number, unique among channels that exist at the same time.
    pub const fn index(self) -> usize {
        self.index as usize
    }
}

/// Why a channel couldn't be added.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AddError {
    /// All of them are in use.
    NoChannels,
    /// A timeout of zero can't be met.
    ZeroTimeout,
}

/// The channel has been deleted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stale;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    Waiting,
    Missed,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    state: State,
    generation: u16,
    period: u64,
    deadline: u64,
}

/// What a feed has done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fed {
    /// It had missed its time and been reported, so it wasn't being timed until now.
    pub revived: bool,
}

/// `N` channels' worth of deadlines. All times are in the kernel's ticks.
#[derive(Clone, Copy, Debug)]
pub struct Table<const N: usize> {
    slots: [Slot; N],
}

impl<const N: usize> Table<N> {
    pub const fn new() -> Self {
        Self {
            slots: [Slot {
                state: State::Free,
                generation: 0,
                period: 0,
                deadline: 0,
            }; N],
        }
    }

    /// Starts a new channel, which has to be fed within `period` from now on.
    pub fn add(&mut self, now: u64, period: u64) -> Result<Channel, AddError> {
        if period == 0 {
            return Err(AddError::ZeroTimeout);
        }
        let index = self
            .slots
            .iter()
            .position(|slot| slot.state == State::Free)
            .ok_or(AddError::NoChannels)?;
        let slot = &mut self.slots[index];
        slot.state = State::Waiting;
        slot.period = period;
        slot.deadline = now.saturating_add(period);
        Ok(Channel {
            index: index as u16,
            generation: slot.generation,
        })
    }

    fn live(&mut self, channel: Channel) -> Result<&mut Slot, Stale> {
        match self.slots.get_mut(channel.index as usize) {
            Some(slot) if slot.state != State::Free && slot.generation == channel.generation => Ok(slot),
            _ => Err(Stale),
        }
    }

    /// Gives a channel another whole period from now.
    pub fn feed(&mut self, channel: Channel, now: u64) -> Result<Fed, Stale> {
        let slot = self.live(channel)?;
        let revived = slot.state == State::Missed;
        slot.state = State::Waiting;
        slot.deadline = now.saturating_add(slot.period);
        Ok(Fed { revived })
    }

    /// Ends a channel. Its handle means nothing after this.
    pub fn delete(&mut self, channel: Channel) -> Result<(), Stale> {
        let slot = self.live(channel)?;
        slot.state = State::Free;
        slot.generation = slot.generation.wrapping_add(1);
        Ok(())
    }

    /// The channel that's been late the longest, if any are, marked so that it's reported once.
    pub fn take_missed(&mut self, now: u64) -> Option<Channel> {
        let index = (0..N)
            .filter(|i| self.slots[*i].state == State::Waiting && self.slots[*i].deadline <= now)
            .min_by_key(|i| self.slots[*i].deadline)?;
        let slot = &mut self.slots[index];
        slot.state = State::Missed;
        Some(Channel {
            index: index as u16,
            generation: slot.generation,
        })
    }

    /// When a channel will be late next, if nothing feeds it.
    pub fn next_deadline(&self) -> Option<u64> {
        self.slots
            .iter()
            .filter(|slot| slot.state == State::Waiting)
            .map(|slot| slot.deadline)
            .min()
    }

    /// When the timer next needs to go off, with something to feed the hardware at least every
    /// `feed_every` ticks if there is that. A channel may be fed after this was worked out, and the
    /// timer isn't told, as that can only make it go off for nothing: it looks and sets itself again.
    pub fn wake_at(&self, now: u64, feed_every: Option<u64>) -> Option<u64> {
        let feed = feed_every.map(|every| now.saturating_add(every));
        match (self.next_deadline(), feed) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// True if the hardware should get fed: nothing's been left late with nobody doing anything.
    pub fn all_on_time(&self) -> bool {
        self.slots.iter().all(|slot| slot.state != State::Missed)
    }
}

impl<const N: usize> Default for Table<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    // verifies: HRM-WDT-003
    #[test]
    fn a_channel_fed_in_time_is_never_reported() {
        let mut table = Table::<2>::new();
        let channel = table.add(100, 10).unwrap();
        assert_eq!(table.next_deadline(), Some(110));
        assert_eq!(table.take_missed(109), None);
        assert_eq!(table.feed(channel, 109), Ok(Fed { revived: false }));
        assert_eq!(table.next_deadline(), Some(119));
        assert_eq!(table.take_missed(118), None);
    }

    // verifies: HRM-WDT-003
    #[test]
    fn a_late_channel_is_reported_once_until_fed() {
        let mut table = Table::<2>::new();
        let channel = table.add(0, 10).unwrap();
        assert_eq!(table.take_missed(10), Some(channel));
        assert_eq!(table.take_missed(1000), None);
        assert!(!table.all_on_time());
        assert_eq!(table.next_deadline(), None);
        assert_eq!(table.feed(channel, 1000), Ok(Fed { revived: true }));
        assert!(table.all_on_time());
        assert_eq!(table.next_deadline(), Some(1010));
        assert_eq!(table.take_missed(1010), Some(channel));
    }

    // verifies: HRM-WDT-003
    #[test]
    fn the_latest_is_reported_first_and_the_others_keep_going() {
        let mut table = Table::<3>::new();
        let late = table.add(0, 30).unwrap();
        let later = table.add(0, 10).unwrap();
        let fine = table.add(0, 100).unwrap();
        assert_eq!(table.next_deadline(), Some(10));
        assert_eq!(table.take_missed(50), Some(later));
        assert_eq!(table.take_missed(50), Some(late));
        assert_eq!(table.take_missed(50), None);
        assert_eq!(table.next_deadline(), Some(100));
        assert_eq!(table.feed(fine, 50), Ok(Fed { revived: false }));
    }

    // verifies: HRM-WDT-003
    #[test]
    fn a_deleted_channels_handle_is_dead_even_when_its_slot_is_reused() {
        let mut table = Table::<1>::new();
        let old = table.add(0, 10).unwrap();
        assert_eq!(table.add(0, 10), Err(AddError::NoChannels));
        table.delete(old).unwrap();
        assert_eq!(table.delete(old), Err(Stale));
        assert_eq!(table.next_deadline(), None);
        let new = table.add(0, 10).unwrap();
        assert_eq!(new.index(), old.index());
        assert_eq!(table.feed(old, 5), Err(Stale));
        assert_eq!(table.delete(old), Err(Stale));
        // The old handle didn't get it another period.
        assert_eq!(table.next_deadline(), Some(10));
        assert_eq!(table.feed(new, 5), Ok(Fed { revived: false }));
    }

    // verifies: HRM-WDT-004
    #[test]
    fn deleting_a_late_channel_lets_the_hardware_be_fed_again() {
        let mut table = Table::<1>::new();
        let channel = table.add(0, 10).unwrap();
        table.take_missed(10);
        assert!(!table.all_on_time());
        table.delete(channel).unwrap();
        assert!(table.all_on_time());
    }

    // verifies: HRM-WDT-003
    #[test]
    fn refuses_a_zero_timeout() {
        assert_eq!(Table::<1>::new().add(0, 0), Err(AddError::ZeroTimeout));
    }

    // verifies: HRM-WDT-004
    #[test]
    fn wakes_for_the_first_of_a_channel_and_the_hardware() {
        let mut table = Table::<1>::new();
        assert_eq!(table.wake_at(5, None), None);
        assert_eq!(table.wake_at(5, Some(100)), Some(105));
        table.add(5, 10).unwrap();
        assert_eq!(table.wake_at(5, None), Some(15));
        assert_eq!(table.wake_at(5, Some(100)), Some(15));
        assert_eq!(table.wake_at(5, Some(3)), Some(8));
    }

    // verifies: HRM-WDT-003
    #[test]
    fn matches_a_model_under_random_operations() {
        // Each channel the model knows of is (handle, period, deadline or None if reported).
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut table = Table::<4>::new();
            let mut model: Vec<(Channel, u64, Option<u64>)> = Vec::new();
            let mut dead: Vec<Channel> = Vec::new();
            let mut now = 0;
            for _ in 0..3000 {
                now += rng.below(6);
                match rng.below(5) {
                    0 => {
                        let period = 1 + rng.below(40);
                        match table.add(now, period) {
                            Ok(channel) => {
                                assert!(model.len() < 4);
                                assert!(!model.iter().any(|m| m.0.index() == channel.index()));
                                model.push((channel, period, Some(now + period)));
                            }
                            Err(error) => {
                                assert_eq!(error, AddError::NoChannels);
                                assert_eq!(model.len(), 4);
                            }
                        }
                    }
                    1 if !model.is_empty() => {
                        let at = rng.below(model.len() as u64) as usize;
                        let was_late = model[at].2.is_none();
                        model[at].2 = Some(now + model[at].1);
                        assert_eq!(table.feed(model[at].0, now), Ok(Fed { revived: was_late }));
                    }
                    2 if !model.is_empty() => {
                        let at = rng.below(model.len() as u64) as usize;
                        let (channel, _, _) = model.remove(at);
                        assert_eq!(table.delete(channel), Ok(()));
                        dead.push(channel);
                    }
                    3 if !dead.is_empty() => {
                        let channel = dead[rng.below(dead.len() as u64) as usize];
                        assert_eq!(table.feed(channel, now), Err(Stale));
                    }
                    _ => {
                        // Earliest deadline first; two at the same moment can go either way.
                        while let Some(channel) = table.take_missed(now) {
                            let first = model.iter().filter_map(|m| m.2).min().unwrap();
                            let entry = model.iter_mut().find(|m| m.0 == channel).unwrap();
                            assert_eq!(entry.2, Some(first));
                            assert!(first <= now);
                            entry.2 = None;
                        }
                        assert!(model.iter().all(|m| m.2.is_none_or(|d| d > now)));
                    }
                }
                assert_eq!(table.next_deadline(), model.iter().filter_map(|m| m.2).min());
                assert_eq!(table.all_on_time(), model.iter().all(|m| m.2.is_some()));
            }
        }
    }
}
