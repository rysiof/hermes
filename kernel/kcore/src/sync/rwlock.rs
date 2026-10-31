//! The rules of a readers-writer lock.
//!
//! Writers come first: once one is waiting, new readers queue behind it, or a steady stream of
//! readers could keep it out forever. The cost is that a steady stream of writers can do the same
//! to readers, and that a reader taking the lock a second time can deadlock against a writer.

/// Who gets the lock when its holders let go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Handoff {
    Nobody,
    /// The most urgent waiting writer.
    Writer,
    /// All the waiting readers.
    Readers,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RwState {
    readers: u32,
    writer: bool,
}

impl RwState {
    pub const fn new() -> Self {
        Self {
            readers: 0,
            writer: false,
        }
    }

    pub const fn readers(&self) -> u32 {
        self.readers
    }

    pub const fn is_write_locked(&self) -> bool {
        self.writer
    }

    /// Takes a read hold if that's allowed right now.
    pub fn try_read(&mut self, writers_waiting: bool) -> bool {
        if self.writer || writers_waiting {
            return false;
        }
        self.readers += 1;
        true
    }

    /// Takes the write hold if that's allowed right now.
    pub fn try_write(&mut self) -> bool {
        if self.writer || self.readers > 0 {
            return false;
        }
        self.writer = true;
        true
    }

    /// A reader lets go. The waiting lists are the kernel's, so it says what they hold.
    pub fn release_read(&mut self, readers_waiting: bool, writers_waiting: bool) -> Handoff {
        assert!(self.readers > 0, "read lock released while not held");
        self.readers -= 1;
        self.next(readers_waiting, writers_waiting)
    }

    pub fn release_write(&mut self, readers_waiting: bool, writers_waiting: bool) -> Handoff {
        assert!(self.writer, "write lock released while not held");
        self.writer = false;
        self.next(readers_waiting, writers_waiting)
    }

    /// The last writer in the queue gave up. Readers it was holding back may now be able to join
    /// those already in, as no release is coming that would otherwise admit them.
    pub fn writer_gave_up(&mut self, readers_waiting: bool, writers_waiting: bool) -> Handoff {
        if readers_waiting && !writers_waiting && !self.writer {
            Handoff::Readers
        } else {
            Handoff::Nobody
        }
    }

    fn next(&self, readers_waiting: bool, writers_waiting: bool) -> Handoff {
        if self.writer || self.readers > 0 {
            Handoff::Nobody
        } else if writers_waiting {
            Handoff::Writer
        } else if readers_waiting {
            Handoff::Readers
        } else {
            Handoff::Nobody
        }
    }

    /// The waiter being woken by a [`Handoff::Writer`] now holds the lock.
    pub fn grant_writer(&mut self) {
        assert!(!self.writer && self.readers == 0, "granting a held lock");
        self.writer = true;
    }

    /// One of the waiters being woken by a [`Handoff::Readers`] now has a hold.
    pub fn grant_reader(&mut self) {
        assert!(!self.writer, "granting a write-locked lock");
        self.readers += 1;
    }
}

impl Default for RwState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn readers_share_and_writers_do_not() {
        let mut lock = RwState::new();
        assert!(lock.try_read(false));
        assert!(lock.try_read(false));
        assert!(!lock.try_write());
        assert_eq!(lock.release_read(false, false), Handoff::Nobody);
        assert_eq!(lock.release_read(false, false), Handoff::Nobody);
        assert!(lock.try_write());
        assert!(!lock.try_write());
        assert!(!lock.try_read(false));
    }

    #[test]
    fn a_waiting_writer_holds_new_readers_back() {
        let mut lock = RwState::new();
        assert!(lock.try_read(false));
        assert!(!lock.try_read(true));
    }

    #[test]
    fn writers_go_before_readers() {
        let mut lock = RwState::new();
        assert!(lock.try_write());
        assert_eq!(lock.release_write(true, true), Handoff::Writer);
        assert!(lock.try_read(false));
        assert_eq!(lock.release_read(true, false), Handoff::Readers);
    }

    #[test]
    fn nothing_is_handed_over_while_a_reader_remains() {
        let mut lock = RwState::new();
        assert!(lock.try_read(false));
        assert!(lock.try_read(false));
        assert_eq!(lock.release_read(true, true), Handoff::Nobody);
    }

    #[test]
    fn readers_join_when_the_last_writer_gives_up() {
        let mut lock = RwState::new();
        assert!(lock.try_read(false));
        assert_eq!(lock.writer_gave_up(true, false), Handoff::Readers);
        assert_eq!(lock.writer_gave_up(true, true), Handoff::Nobody);
        assert_eq!(lock.writer_gave_up(false, false), Handoff::Nobody);
    }

    // Simulates threads against queues, and checks exclusion and that nobody is left stranded.
    #[test]
    fn stays_exclusive_and_never_strands_a_waiter() {
        for seed in 0..50 {
            let mut rng = Rng::new(seed);
            let mut lock = RwState::new();
            let (mut holding_read, mut holding_write) = (0u32, 0u32);
            let (mut waiting_read, mut waiting_write) = (0u32, 0u32);
            for _ in 0..4000 {
                let handoff = match rng.below(6) {
                    0 => {
                        if lock.try_read(waiting_write > 0) {
                            holding_read += 1;
                        } else {
                            waiting_read += 1;
                        }
                        Handoff::Nobody
                    }
                    1 => {
                        if lock.try_write() {
                            holding_write += 1;
                        } else {
                            waiting_write += 1;
                        }
                        Handoff::Nobody
                    }
                    2 if holding_read > 0 => {
                        holding_read -= 1;
                        lock.release_read(waiting_read > 0, waiting_write > 0)
                    }
                    3 if holding_write > 0 => {
                        holding_write -= 1;
                        lock.release_write(waiting_read > 0, waiting_write > 0)
                    }
                    4 if waiting_read > 0 => {
                        waiting_read -= 1;
                        Handoff::Nobody
                    }
                    5 if waiting_write > 0 => {
                        waiting_write -= 1;
                        if waiting_write == 0 {
                            lock.writer_gave_up(waiting_read > 0, false)
                        } else {
                            Handoff::Nobody
                        }
                    }
                    _ => Handoff::Nobody,
                };
                match handoff {
                    Handoff::Nobody => {}
                    Handoff::Writer => {
                        lock.grant_writer();
                        waiting_write -= 1;
                        holding_write += 1;
                    }
                    Handoff::Readers => {
                        while waiting_read > 0 {
                            lock.grant_reader();
                            waiting_read -= 1;
                            holding_read += 1;
                        }
                    }
                }
                assert!(holding_write <= 1);
                assert!(holding_write == 0 || holding_read == 0);
                assert_eq!(lock.readers(), holding_read);
                assert_eq!(lock.is_write_locked(), holding_write == 1);
                // A free lock has nobody waiting for it. A free lock with waiters would be
                // waiters who will never be woken.
                if holding_read == 0 && holding_write == 0 {
                    assert_eq!(waiting_read + waiting_write, 0, "a free lock with waiters");
                }
                // Readers wait only while a writer holds the lock or is ahead of them.
                if waiting_read > 0 {
                    assert!(holding_write > 0 || waiting_write > 0, "readers kept out for nothing");
                }
            }
        }
    }
}
