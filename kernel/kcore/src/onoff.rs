//! Sharing something that takes time to turn on and off, after Zephyr's `onoff`: whoever needs it asks,
//! the first one starts it, the last one to let go stops it, and everybody hears when it's ready.
//!
//! Starting and stopping happen outside whatever lock is around this, and may finish straight away or
//! from an interrupt much later. So nothing here calls anything. Requests and completions only change
//! the state, and [`Manager::next_work`] hands out what's to be done next, one thing at a time, for one
//! caller at a time to do with no lock held. Something that happens meanwhile, even from inside what's
//! being done, is picked up by the same loop. That's the shape of Zephyr's `process_event`, without its
//! flags for being called from within itself.

/// The states of the service.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    /// Being started.
    ToOn,
    On,
    /// Being stopped.
    ToOff,
    /// A transition failed, and it stays here until a [`Manager::reset`] works.
    Error,
    /// Being reset.
    Resetting,
}

/// Why a request wasn't taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnOffError {
    /// It's failed and hasn't been reset. Zephyr's `-EIO`.
    Failed,
    /// Too many users or too many waiting. Zephyr's `-EAGAIN`, though its waiting list has no limit.
    TooMany,
    /// A release with nobody holding it, or while it isn't on. Zephyr's `-ENOTSUP`.
    NotHeld,
    /// A reset when nothing's wrong, or a cancel of something that isn't waiting. Zephyr's `-EALREADY`.
    Already,
}

/// A thing to run, which has to end with a call to [`Manager::complete`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transition {
    Start,
    Stop,
    Reset,
}

/// What [`Manager::next_work`] wants done.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Work<C> {
    /// Tell whoever's watching that the state's changed. `result` is what the transition returned, if
    /// one has just ended.
    Monitors {
        state: State,
        result: i32,
    },
    /// Tell one client how its request went. Negative `result`s mean the request failed, and the client
    /// doesn't have a hold.
    Notify {
        client: C,
        state: State,
        result: i32,
    },
    Transition(Transition),
}

/// `Q` is how many clients can be waiting at once, or being told.
pub struct Manager<C, const Q: usize> {
    state: State,
    refs: u16,
    waiting: [Option<C>; Q],
    told: [Option<(C, State, i32)>; Q],
    monitor: Option<(State, i32)>,
    transition: Option<Transition>,
    completed: Option<i32>,
}

impl<C: Copy + PartialEq, const Q: usize> Manager<C, Q> {
    pub const fn new() -> Self {
        Self {
            state: State::Off,
            refs: 0,
            waiting: [None; Q],
            told: [None; Q],
            monitor: None,
            transition: None,
            completed: None,
        }
    }

    pub const fn state(&self) -> State {
        self.state
    }

    pub const fn refs(&self) -> u16 {
        self.refs
    }

    pub const fn has_error(&self) -> bool {
        matches!(self.state, State::Error | State::Resetting)
    }

    fn enqueue(&mut self, client: C) -> Result<(), OnOffError> {
        let slot = self
            .waiting
            .iter_mut()
            .find(|s| s.is_none())
            .ok_or(OnOffError::TooMany)?;
        *slot = Some(client);
        Ok(())
    }

    fn tell(&mut self, client: C, state: State, result: i32) -> Result<(), OnOffError> {
        let slot = self.told.iter_mut().find(|s| s.is_none()).ok_or(OnOffError::TooMany)?;
        *slot = Some((client, state, result));
        Ok(())
    }

    /// Asks for the service. If it's on, the client has its hold and hears so at once.
    pub fn request(&mut self, client: C) -> Result<(), OnOffError> {
        if self.refs == u16::MAX {
            return Err(OnOffError::TooMany);
        }
        match self.state {
            State::On => {
                self.tell(client, State::On, 0)?;
                self.refs += 1;
                Ok(())
            }
            State::Off | State::ToOn | State::ToOff => self.enqueue(client),
            State::Error | State::Resetting => Err(OnOffError::Failed),
        }
    }

    /// Gives up a hold. The last one out starts it stopping.
    pub fn release(&mut self) -> Result<(), OnOffError> {
        if self.state != State::On || self.refs == 0 {
            return Err(OnOffError::NotHeld);
        }
        self.refs -= 1;
        Ok(())
    }

    /// Asks for a failed service to be put right. The client hears when that's over.
    pub fn reset(&mut self, client: C) -> Result<(), OnOffError> {
        if !self.has_error() {
            return Err(OnOffError::Already);
        }
        self.enqueue(client)
    }

    /// Takes a client off the waiting list, so that it won't be told anything. If it's on its way to being
    /// told, it's too late. Starting isn't stopped: if nobody's left when that's over, it stops again.
    pub fn cancel(&mut self, client: C) -> Result<State, OnOffError> {
        let slot = self
            .waiting
            .iter_mut()
            .find(|s| **s == Some(client))
            .ok_or(OnOffError::Already)?;
        *slot = None;
        Ok(self.state)
    }

    /// A transition has finished, one way or the other. From anywhere, at any time after it was begun.
    pub fn complete(&mut self, result: i32) {
        self.completed = Some(result);
    }

    fn change_state(&mut self, state: State, result: i32) {
        self.state = state;
        self.monitor = Some((state, result));
    }

    /// Moves everyone waiting to being told about `state`.
    fn tell_waiting(&mut self, state: State, result: i32) {
        for index in 0..Q {
            if let Some(client) = self.waiting[index].take() {
                // The same number of slots, and nobody's told until `told` is empty.
                let told = self.tell(client, state, result);
                debug_assert!(told.is_ok());
            }
        }
    }

    fn on_completed(&mut self, result: i32) {
        if result < 0 {
            // Holds are all gone, as there's nothing left to hold.
            self.refs = 0;
            self.change_state(State::Error, result);
            self.tell_waiting(State::Error, result);
            return;
        }
        match self.state {
            State::ToOn => {
                self.refs = self.waiting.iter().flatten().count() as u16;
                self.change_state(State::On, result);
                self.tell_waiting(State::On, result);
            }
            State::Resetting => {
                self.change_state(State::Off, result);
                self.tell_waiting(State::Off, result);
            }
            // Anyone waiting now wants it started again, which `next_work` sees to.
            State::ToOff => self.change_state(State::Off, result),
            _ => debug_assert!(false, "a transition completed with none running"),
        }
    }

    /// The next thing to do, with whatever lock this is under let go before doing it. None means that's all.
    pub fn next_work(&mut self) -> Option<Work<C>> {
        loop {
            if let Some((state, result)) = self.monitor.take() {
                return Some(Work::Monitors { state, result });
            }
            if let Some(entry) = self.told.iter_mut().find(|s| s.is_some()) {
                let (client, state, result) = entry.take()?;
                return Some(Work::Notify { client, state, result });
            }
            if let Some(transition) = self.transition.take() {
                return Some(Work::Transition(transition));
            }
            if let Some(result) = self.completed.take() {
                self.on_completed(result);
                continue;
            }
            let anyone_waiting = self.waiting.iter().any(Option::is_some);
            let (state, transition) = match self.state {
                State::Off if anyone_waiting => (State::ToOn, Transition::Start),
                State::On if self.refs == 0 => (State::ToOff, Transition::Stop),
                State::Error if anyone_waiting => (State::Resetting, Transition::Reset),
                _ => return None,
            };
            self.change_state(state, 0);
            self.transition = Some(transition);
        }
    }
}

impl<C: Copy + PartialEq, const Q: usize> Default for Manager<C, Q> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    type M = Manager<u32, 4>;

    /// Everything until there's a transition running or nothing left to do.
    fn drain(manager: &mut M) -> Vec<Work<u32>> {
        let mut all = Vec::new();
        while let Some(work) = manager.next_work() {
            all.push(work);
        }
        all
    }

    fn notifications(work: &[Work<u32>]) -> Vec<(u32, State, i32)> {
        work.iter()
            .filter_map(|w| match *w {
                Work::Notify { client, state, result } => Some((client, state, result)),
                _ => None,
            })
            .collect()
    }

    fn transitions(work: &[Work<u32>]) -> Vec<Transition> {
        work.iter()
            .filter_map(|w| match *w {
                Work::Transition(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_first_starts_it_and_the_rest_wait_for_that() {
        let mut m = M::new();
        m.request(1).unwrap();
        assert_eq!(transitions(&drain(&mut m)), [Transition::Start]);
        assert_eq!(m.state(), State::ToOn);
        m.request(2).unwrap();
        assert!(transitions(&drain(&mut m)).is_empty(), "already starting");
        m.complete(7);
        let work = drain(&mut m);
        assert_eq!(notifications(&work), [(1, State::On, 7), (2, State::On, 7)]);
        assert_eq!((m.state(), m.refs()), (State::On, 2));
    }

    #[test]
    fn once_on_a_request_is_answered_without_a_transition() {
        let mut m = M::new();
        m.request(1).unwrap();
        drain(&mut m);
        m.complete(0);
        drain(&mut m);
        m.request(2).unwrap();
        let work = drain(&mut m);
        assert_eq!(notifications(&work), [(2, State::On, 0)]);
        assert!(transitions(&work).is_empty());
        assert_eq!(m.refs(), 2);
    }

    #[test]
    fn only_the_last_release_stops_it() {
        let mut m = M::new();
        m.request(1).unwrap();
        m.request(2).unwrap();
        drain(&mut m);
        m.complete(0);
        drain(&mut m);
        m.release().unwrap();
        assert!(transitions(&drain(&mut m)).is_empty());
        m.release().unwrap();
        assert_eq!(transitions(&drain(&mut m)), [Transition::Stop]);
        assert_eq!(m.state(), State::ToOff);
        assert_eq!(m.release(), Err(OnOffError::NotHeld));
    }

    #[test]
    fn a_request_while_stopping_starts_it_again_afterwards() {
        let mut m = M::new();
        m.request(1).unwrap();
        drain(&mut m);
        m.complete(0);
        drain(&mut m);
        m.release().unwrap();
        drain(&mut m);
        m.request(2).unwrap();
        assert!(transitions(&drain(&mut m)).is_empty(), "stopping must finish first");
        m.complete(0);
        let work = drain(&mut m);
        assert_eq!(transitions(&work), [Transition::Start]);
        assert!(notifications(&work).is_empty());
        m.complete(0);
        assert_eq!(notifications(&drain(&mut m)), [(2, State::On, 0)]);
    }

    #[test]
    fn a_failed_start_tells_everyone_and_refuses_more_until_reset() {
        let mut m = M::new();
        m.request(1).unwrap();
        m.request(2).unwrap();
        drain(&mut m);
        m.complete(-5);
        assert_eq!(
            notifications(&drain(&mut m)),
            [(1, State::Error, -5), (2, State::Error, -5)]
        );
        assert_eq!((m.state(), m.refs()), (State::Error, 0));
        assert_eq!(m.request(3), Err(OnOffError::Failed));
        m.reset(3).unwrap();
        assert_eq!(transitions(&drain(&mut m)), [Transition::Reset]);
        assert_eq!(m.state(), State::Resetting);
        assert_eq!(m.request(4), Err(OnOffError::Failed));
        m.complete(0);
        assert_eq!(notifications(&drain(&mut m)), [(3, State::Off, 0)]);
        assert_eq!(m.state(), State::Off);
        m.request(4).unwrap();
        assert_eq!(transitions(&drain(&mut m)), [Transition::Start]);
    }

    #[test]
    fn a_failed_reset_stays_failed() {
        let mut m = M::new();
        m.request(1).unwrap();
        drain(&mut m);
        m.complete(-1);
        drain(&mut m);
        m.reset(2).unwrap();
        drain(&mut m);
        m.complete(-2);
        assert_eq!(notifications(&drain(&mut m)), [(2, State::Error, -2)]);
        assert_eq!(m.state(), State::Error);
    }

    #[test]
    fn a_reset_with_nothing_wrong_is_refused() {
        let mut m = M::new();
        assert_eq!(m.reset(1), Err(OnOffError::Already));
    }

    #[test]
    fn with_everyone_cancelled_it_finishes_starting_and_stops_again() {
        let mut m = M::new();
        m.request(1).unwrap();
        drain(&mut m);
        assert_eq!(m.cancel(1), Ok(State::ToOn));
        assert_eq!(m.cancel(1), Err(OnOffError::Already));
        m.complete(0);
        let work = drain(&mut m);
        assert!(notifications(&work).is_empty());
        assert_eq!(transitions(&work), [Transition::Stop]);
        assert_eq!(m.refs(), 0);
    }

    #[test]
    fn a_transition_finishing_at_once_loses_nothing() {
        // As a transition that completes before it returns: it's all picked up by the same loop.
        let mut m = M::new();
        m.request(1).unwrap();
        let mut told = Vec::new();
        while let Some(work) = m.next_work() {
            match work {
                Work::Transition(_) => m.complete(0),
                Work::Notify { client, .. } => told.push(client),
                Work::Monitors { .. } => {}
            }
        }
        assert_eq!(told, [1]);
        assert_eq!(m.state(), State::On);
    }

    #[test]
    fn monitors_see_every_state_in_order() {
        let mut m = M::new();
        m.request(1).unwrap();
        let mut seen = Vec::new();
        while let Some(work) = m.next_work() {
            match work {
                Work::Monitors { state, .. } => seen.push(state),
                Work::Transition(_) => m.complete(0),
                Work::Notify { .. } => {
                    m.release().unwrap();
                }
            }
        }
        assert_eq!(seen, [State::ToOn, State::On, State::ToOff, State::Off]);
    }

    #[test]
    fn a_full_list_is_refused_and_costs_nothing() {
        let mut m = M::new();
        for client in 0..4 {
            m.request(client).unwrap();
        }
        assert_eq!(m.request(9), Err(OnOffError::TooMany));
        drain(&mut m);
        m.complete(0);
        assert_eq!(notifications(&drain(&mut m)).len(), 4);
        assert_eq!(m.refs(), 4);
    }

    /// Under random requests, releases, failures and resets, holds always add up, a client hears exactly
    /// once, and nothing is ever started twice over.
    #[test]
    fn agrees_with_a_model_under_random_operations() {
        let mut rng = Rng::new(0x0f0f);
        let mut m = M::new();
        let mut next_client = 0u32;
        let mut waiting: Vec<u32> = Vec::new();
        let mut holds = 0u32;
        let mut running: Option<Transition> = None;
        for _ in 0..200_000 {
            match rng.below(5) {
                0 => {
                    next_client += 1;
                    if m.request(next_client).is_ok() {
                        waiting.push(next_client);
                    }
                }
                1 => {
                    if m.release().is_ok() {
                        holds -= 1;
                    }
                }
                2 if !waiting.is_empty() => {
                    let client = waiting[rng.pick(waiting.len())];
                    if m.cancel(client).is_ok() {
                        waiting.retain(|c| *c != client);
                    }
                }
                3 if running.is_some() => {
                    m.complete(if rng.below(8) == 0 { -1 } else { 0 });
                    running = None;
                }
                _ if m.state() == State::Error => {
                    next_client += 1;
                    if m.reset(next_client).is_ok() {
                        waiting.push(next_client);
                    }
                }
                _ => {}
            }
            while let Some(work) = m.next_work() {
                match work {
                    Work::Transition(t) => {
                        assert!(running.is_none(), "{t:?} on top of {running:?}");
                        running = Some(t);
                    }
                    Work::Notify { client, result, state } => {
                        let at = waiting.iter().position(|c| *c == client);
                        waiting.swap_remove(at.expect("told twice, or told after a cancel"));
                        if result >= 0 && state == State::On {
                            holds += 1;
                        } else if result < 0 {
                            assert_eq!(state, State::Error);
                        }
                    }
                    Work::Monitors { .. } => {}
                }
            }
            if m.state() == State::Error {
                holds = 0;
            }
            assert_eq!(u32::from(m.refs()), holds);
            let transitioning = matches!(m.state(), State::ToOn | State::ToOff | State::Resetting);
            assert_eq!(transitioning, running.is_some(), "in {:?}", m.state());
        }
    }
}
