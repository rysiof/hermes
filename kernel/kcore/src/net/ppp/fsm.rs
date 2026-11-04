//! RFC 1661 §4's option negotiation automaton, which LCP and IPCP each have one of: its ten states, its
//! sixteen events and the actions each takes, as the RFC's table has them, with the restart timer and
//! counter. What a packet says, and so which event it is, is the protocol's to decide; this only says
//! what to do about it, as a list of [`Action`]s to carry out in order.

/// RFC 1661's Restart timer, and the most Configure-Requests and Terminate-Requests to send.
pub const RESTART_MS: u64 = 3000;
pub const MAX_CONFIGURE: u8 = 10;
pub const MAX_TERMINATE: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Initial,
    Starting,
    Closed,
    Stopped,
    Closing,
    Stopping,
    ReqSent,
    AckRcvd,
    AckSent,
    Opened,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Up,
    Down,
    Open,
    Close,
    /// A Configure-Request that's acceptable, or not.
    RcrGood,
    RcrBad,
    /// A Configure-Ack for the request outstanding.
    Rca,
    /// A Configure-Nak or Configure-Reject for it.
    Rcn,
    /// A Terminate-Request, and a Terminate-Ack.
    Rtr,
    Rta,
    /// A code that isn't known.
    Ruc,
    /// A Code-Reject or Protocol-Reject that can be lived with, or that can't.
    RxjGood,
    RxjBad,
    /// An Echo-Request, Echo-Reply or Discard-Request.
    Rxr,
}

/// What the protocol is to do, in the order given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// This layer up, down, started, finished.
    Tlu,
    Tld,
    Tls,
    Tlf,
    /// Send a Configure-Request, Configure-Ack, Configure-Nak or Reject, Terminate-Request, Terminate-Ack,
    /// Code-Reject, Echo-Reply.
    Scr,
    Sca,
    Scn,
    Str,
    Sta,
    Scj,
    Ser,
}

/// What one event leads to: three actions at most, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Actions {
    list: [Option<Action>; 3],
}

impl Actions {
    fn of(actions: &[Action]) -> Self {
        let mut list = [None; 3];
        for (slot, action) in list.iter_mut().zip(actions) {
            *slot = Some(*action);
        }
        Self { list }
    }

    pub fn iter(&self) -> impl Iterator<Item = Action> + '_ {
        self.list.iter().flatten().copied()
    }

    pub fn contains(&self, action: Action) -> bool {
        self.iter().any(|a| a == action)
    }
}

/// One automaton, with its timer as the time it next goes off.
#[derive(Clone, Copy, Debug)]
pub struct Fsm {
    state: State,
    counter: u8,
    deadline: Option<u64>,
    pub restart_ms: u64,
    pub max_configure: u8,
    pub max_terminate: u8,
}

impl Default for Fsm {
    fn default() -> Self {
        Self::new()
    }
}

impl Fsm {
    pub const fn new() -> Self {
        Self {
            state: State::Initial,
            counter: 0,
            deadline: None,
            restart_ms: RESTART_MS,
            max_configure: MAX_CONFIGURE,
            max_terminate: MAX_TERMINATE,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn is_opened(&self) -> bool {
        self.state == State::Opened
    }

    /// When the restart timer goes off, if it's running.
    pub fn deadline(&self) -> Option<u64> {
        self.deadline
    }

    /// The restart timer's expiry, if it's due: TO+ or TO-, by what's left of the counter.
    pub fn poll(&mut self, now: u64) -> Actions {
        match self.deadline {
            Some(at) if now >= at => {
                self.deadline = None;
                self.timeout(now)
            }
            _ => Actions::default(),
        }
    }

    fn irc_configure(&mut self) {
        self.counter = self.max_configure;
    }

    fn irc_terminate(&mut self) {
        self.counter = self.max_terminate;
    }

    /// Sending a request starts the timer and uses up one of the counter.
    fn sent(&mut self, now: u64) {
        self.counter = self.counter.saturating_sub(1);
        self.deadline = Some(now + self.restart_ms);
    }

    fn go(&mut self, state: State, now: u64, actions: &[Action]) -> Actions {
        for action in actions {
            if matches!(action, Action::Scr | Action::Str) {
                self.sent(now);
            }
        }
        self.state = state;
        // The timer only runs in the states that wait for an answer.
        if !matches!(
            state,
            State::Closing | State::Stopping | State::ReqSent | State::AckRcvd | State::AckSent
        ) {
            self.deadline = None;
        }
        Actions::of(actions)
    }

    fn timeout(&mut self, now: u64) -> Actions {
        use Action::*;
        use State::*;
        let plus = self.counter > 0;
        match (self.state, plus) {
            (Closing, true) => self.go(Closing, now, &[Str]),
            (Stopping, true) => self.go(Stopping, now, &[Str]),
            (ReqSent | AckRcvd, true) => self.go(ReqSent, now, &[Scr]),
            (AckSent, true) => self.go(AckSent, now, &[Scr]),
            (Closing, false) => self.go(Closed, now, &[Tlf]),
            (Stopping | ReqSent | AckRcvd | AckSent, false) => self.go(Stopped, now, &[Tlf]),
            _ => Actions::default(),
        }
    }

    /// Takes an event and moves, returning what's to be done. An event the state has no transition for does nothing.
    pub fn event(&mut self, event: Event, now: u64) -> Actions {
        use Action::*;
        use Event::*;
        use State::*;
        let state = self.state;
        match (event, state) {
            (Up, Initial) => self.go(Closed, now, &[]),
            (Up, Starting) => {
                self.irc_configure();
                self.go(ReqSent, now, &[Scr])
            }
            (Down, Closed | Closing) => self.go(Initial, now, &[]),
            (Down, Stopped) => self.go(Starting, now, &[Tls]),
            (Down, Stopping | ReqSent | AckRcvd | AckSent) => self.go(Starting, now, &[]),
            (Down, Opened) => self.go(Starting, now, &[Tld]),
            (Open, Initial) => self.go(Starting, now, &[Tls]),
            (Open, Closed) => {
                self.irc_configure();
                self.go(ReqSent, now, &[Scr])
            }
            (Open, Closing) => self.go(Stopping, now, &[]),
            (Close, Starting) => self.go(Initial, now, &[Tlf]),
            (Close, Stopped) => self.go(Closed, now, &[]),
            (Close, Stopping) => self.go(Closing, now, &[]),
            (Close, ReqSent | AckRcvd | AckSent) => {
                self.irc_terminate();
                self.go(Closing, now, &[Str])
            }
            (Close, Opened) => {
                self.irc_terminate();
                self.go(Closing, now, &[Tld, Str])
            }
            (RcrGood | RcrBad | Rca | Rcn | Rtr, Closed) => self.go(Closed, now, &[Sta]),
            (RcrGood, Stopped) => {
                self.irc_configure();
                self.go(AckSent, now, &[Scr, Sca])
            }
            (RcrBad, Stopped) => {
                self.irc_configure();
                self.go(ReqSent, now, &[Scr, Scn])
            }
            (RcrGood, ReqSent | AckSent) => self.go(AckSent, now, &[Sca]),
            (RcrGood, AckRcvd) => self.go(Opened, now, &[Sca, Tlu]),
            (RcrGood, Opened) => self.go(AckSent, now, &[Tld, Scr, Sca]),
            (RcrBad, ReqSent | AckSent) => self.go(ReqSent, now, &[Scn]),
            (RcrBad, AckRcvd) => self.go(AckRcvd, now, &[Scn]),
            (RcrBad, Opened) => self.go(ReqSent, now, &[Tld, Scr, Scn]),
            (Rca | Rcn, Stopped) => self.go(Stopped, now, &[Sta]),
            (Rca, ReqSent) => {
                self.irc_configure();
                self.go(AckRcvd, now, &[])
            }
            (Rca | Rcn, AckRcvd) => self.go(ReqSent, now, &[Scr]),
            (Rca, AckSent) => {
                self.irc_configure();
                self.go(Opened, now, &[Tlu])
            }
            (Rca | Rcn, Opened) => self.go(ReqSent, now, &[Tld, Scr]),
            (Rcn, ReqSent) => {
                self.irc_configure();
                self.go(ReqSent, now, &[Scr])
            }
            (Rcn, AckSent) => {
                self.irc_configure();
                self.go(AckSent, now, &[Scr])
            }
            (Rtr, Stopped | Closing | Stopping) => self.go(state, now, &[Sta]),
            (Rtr, ReqSent | AckRcvd | AckSent) => self.go(ReqSent, now, &[Sta]),
            (Rtr, Opened) => {
                // zrc: the counter at zero, so that the timer's next expiry is TO-.
                self.counter = 0;
                let actions = self.go(Stopping, now, &[Tld, Sta]);
                self.deadline = Some(now + self.restart_ms);
                actions
            }
            (Rta, Closing) => self.go(Closed, now, &[Tlf]),
            (Rta, Stopping) => self.go(Stopped, now, &[Tlf]),
            (Rta, AckRcvd) => self.go(ReqSent, now, &[]),
            (Rta, Opened) => self.go(ReqSent, now, &[Tld, Scr]),
            (Ruc, Closed | Stopped | Closing | Stopping | ReqSent | AckRcvd | AckSent | Opened) => {
                self.go(state, now, &[Scj])
            }
            (RxjGood, AckRcvd) => self.go(ReqSent, now, &[]),
            (RxjBad, Closed | Closing) => self.go(Closed, now, &[Tlf]),
            (RxjBad, Stopped | Stopping | ReqSent | AckRcvd | AckSent) => self.go(Stopped, now, &[Tlf]),
            (RxjBad, Opened) => {
                self.irc_terminate();
                self.go(Stopping, now, &[Tld, Str])
            }
            (Rxr, Opened) => self.go(Opened, now, &[Ser]),
            // Everything else stays where it is and does nothing: the table's blanks, and its "same state" entries.
            _ => Actions::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Action::*;
    use super::Event::*;
    use super::State::*;
    use super::*;
    use std::vec::Vec;

    fn run(fsm: &mut Fsm, event: Event) -> Vec<Action> {
        fsm.event(event, 0).iter().collect()
    }

    #[test]
    fn the_usual_way_up_and_down() {
        let mut fsm = Fsm::new();
        assert_eq!(run(&mut fsm, Open), [Tls]);
        assert_eq!(fsm.state(), Starting);
        assert_eq!(run(&mut fsm, Up), [Scr]);
        assert_eq!(fsm.state(), ReqSent);
        assert_eq!(run(&mut fsm, RcrGood), [Sca]);
        assert_eq!(fsm.state(), AckSent);
        assert_eq!(run(&mut fsm, Rca), [Tlu]);
        assert!(fsm.is_opened());
        assert_eq!(fsm.deadline(), None);
        assert_eq!(run(&mut fsm, Rxr), [Ser]);
        assert_eq!(run(&mut fsm, Close), [Tld, Str]);
        assert_eq!(fsm.state(), Closing);
        assert_eq!(run(&mut fsm, Rta), [Tlf]);
        assert_eq!(fsm.state(), Closed);
        assert_eq!(run(&mut fsm, Down), []);
        assert_eq!(fsm.state(), Initial);
    }

    #[test]
    fn our_ack_first_then_theirs() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Up);
        assert_eq!(fsm.state(), Closed);
        assert_eq!(run(&mut fsm, Open), [Scr]);
        assert_eq!(run(&mut fsm, Rca), []);
        assert_eq!(fsm.state(), AckRcvd);
        assert_eq!(run(&mut fsm, RcrBad), [Scn]);
        assert_eq!(fsm.state(), AckRcvd);
        assert_eq!(run(&mut fsm, RcrGood), [Sca, Tlu]);
        assert!(fsm.is_opened());
    }

    #[test]
    fn nothing_opens_without_both_acks() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Open);
        run(&mut fsm, Up);
        // Their request acked, ours never: still waiting, and the timer runs.
        run(&mut fsm, RcrGood);
        assert_eq!(fsm.state(), AckSent);
        assert!(fsm.deadline().is_some());
        // A Nak for ours sends another, and still isn't open.
        assert_eq!(run(&mut fsm, Rcn), [Scr]);
        assert_eq!(fsm.state(), AckSent);
        // A Configure-Ack in Req-Sent isn't open either: theirs hasn't been acked.
        let mut other = Fsm::new();
        run(&mut other, Open);
        run(&mut other, Up);
        assert_eq!(run(&mut other, Rca), []);
        assert!(!other.is_opened());
    }

    #[test]
    fn a_request_when_open_starts_again() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Open);
        run(&mut fsm, Up);
        run(&mut fsm, RcrGood);
        run(&mut fsm, Rca);
        assert_eq!(run(&mut fsm, RcrGood), [Tld, Scr, Sca]);
        assert_eq!(fsm.state(), AckSent);
        run(&mut fsm, Rca);
        assert_eq!(run(&mut fsm, Rtr), [Tld, Sta]);
        assert_eq!(fsm.state(), Stopping);
        // With the counter at zero, the timer's next expiry finishes it.
        let at = fsm.deadline().unwrap();
        assert_eq!(fsm.poll(at).iter().collect::<Vec<_>>(), [Tlf]);
        assert_eq!(fsm.state(), Stopped);
    }

    #[test]
    fn requests_go_again_until_the_counter_runs_out() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Open);
        run(&mut fsm, Up);
        let mut sent = 1;
        let mut now;
        loop {
            now = fsm.deadline().expect("the timer runs while waiting");
            let actions: Vec<Action> = fsm.poll(now).iter().collect();
            if actions == [Scr] {
                sent += 1;
                continue;
            }
            assert_eq!(actions, [Tlf]);
            break;
        }
        assert_eq!(sent, MAX_CONFIGURE);
        assert_eq!(fsm.state(), Stopped);
        assert_eq!(now, u64::from(MAX_CONFIGURE) * RESTART_MS);
        // Stopped answers a request by starting again.
        assert_eq!(run(&mut fsm, RcrGood), [Scr, Sca]);
        assert_eq!(fsm.state(), AckSent);
    }

    #[test]
    fn rejects_and_unknown_codes() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Open);
        run(&mut fsm, Up);
        assert_eq!(run(&mut fsm, Ruc), [Scj]);
        assert_eq!(fsm.state(), ReqSent);
        assert_eq!(run(&mut fsm, RxjBad), [Tlf]);
        assert_eq!(fsm.state(), Stopped);
        let mut open = Fsm::new();
        run(&mut open, Open);
        run(&mut open, Up);
        run(&mut open, RcrGood);
        run(&mut open, Rca);
        assert_eq!(run(&mut open, RxjBad), [Tld, Str]);
        assert_eq!(open.state(), Stopping);
    }

    #[test]
    fn closed_answers_everything_with_a_terminate_ack() {
        let mut fsm = Fsm::new();
        run(&mut fsm, Up);
        for event in [RcrGood, RcrBad, Rca, Rcn, Rtr] {
            assert_eq!(run(&mut fsm, event), [Sta]);
            assert_eq!(fsm.state(), Closed);
        }
        assert_eq!(run(&mut fsm, Rxr), []);
    }
}
