//! What a flight controller does when it can't go on flying as it was: when the RC link goes, when GNSS
//! goes and something needed it, or when its own control loop misses its deadline.
//!
//! After Betaflight's failsafe in two stages. In the first, the sticks are taken as level and the
//! throttle as a hover, for as long as `hold_ms`, which a link that's only glitched comes back within.
//! Then the second lands: throttle at `land_throttle` for `land_ms`, then the motors stop. A late control
//! loop goes straight to stopping, as nothing it computes can be trusted. Having stopped, it stays
//! stopped until the pilot disarms, with the link back, so that motors never start by themselves.
//!
//! A link counts as back only after `recover_ms` of good frames, so that one stray frame in a dying link
//! doesn't end a failsafe. A receiver's own failsafe flag, as SBUS has, is a lost link whatever frames say.
//! All times are milliseconds of whatever clock the caller has: this keeps none of its own.

/// What can put it into failsafe, as bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Causes(u8);

impl Causes {
    pub const NONE: Self = Self(0);
    /// No RC frame for longer than `rc_timeout_ms`.
    pub const RC_LOST: Self = Self(1 << 0);
    /// The receiver said it's lost the transmitter.
    pub const RC_FAILSAFE: Self = Self(1 << 1);
    /// No GNSS fix for longer than `gnss_timeout_ms`, when it's needed.
    pub const GNSS_LOST: Self = Self(1 << 2);
    /// The control loop missed its deadline.
    pub const LOOP_LATE: Self = Self(1 << 3);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    const fn with(self, other: Self, set: bool) -> Self {
        if set {
            Self(self.0 | other.0)
        } else {
            Self(self.0 & !other.0)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    pub rc_timeout_ms: u64,
    /// None if nothing needs GNSS.
    pub gnss_timeout_ms: Option<u64>,
    pub hold_ms: u64,
    pub land_ms: u64,
    pub recover_ms: u64,
    /// Throttle while holding and landing, in whatever the mixer's units are.
    pub hover_throttle: u16,
    pub land_throttle: u16,
}

impl Config {
    /// Betaflight's defaults where it has them: 100 ms for the link, a hold of 1 s, a landing of 10 s, half
    /// a second of good frames to recover.
    pub const DEFAULT: Self = Self {
        rc_timeout_ms: 100,
        gnss_timeout_ms: None,
        hold_ms: 1000,
        land_ms: 10_000,
        recover_ms: 500,
        hover_throttle: 500,
        land_throttle: 350,
    };
}

/// What the outputs are to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// As the pilot says.
    Fly,
    /// Level, at this throttle: stage one.
    Hold { throttle: u16 },
    /// Level, at this throttle, until stopping: stage two.
    Land { throttle: u16 },
    /// Motors stopped.
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Normal,
    Hold { since: u64 },
    Land { since: u64 },
    Stopped,
}

/// Where it is, and why.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    pub action: Action,
    /// What's wrong now.
    pub causes: Causes,
    /// Times it's gone into failsafe.
    pub entered: u32,
}

pub struct Supervisor {
    config: Config,
    stage: Stage,
    causes: Causes,
    last_rc: Option<u64>,
    /// Since when frames have been good again, while in failsafe.
    good_since: Option<u64>,
    last_fix: Option<u64>,
    entered: u32,
    /// Disarmed by the pilot, which is the only way out of stopping.
    disarmed: bool,
}

impl Supervisor {
    /// Until there's been a frame, the link counts as lost: it starts in failsafe, and has to recover.
    pub const fn new(config: Config) -> Self {
        Self {
            config,
            stage: Stage::Stopped,
            causes: Causes::RC_LOST,
            last_rc: None,
            good_since: None,
            last_fix: None,
            entered: 0,
            disarmed: true,
        }
    }

    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// A good RC frame came at `now`, with the receiver's failsafe flag, if it has one.
    pub fn rc_frame(&mut self, now: u64, receiver_failsafe: bool) {
        self.causes = self.causes.with(Causes::RC_FAILSAFE, receiver_failsafe);
        if receiver_failsafe {
            self.good_since = None;
            return;
        }
        self.last_rc = Some(now);
        if self.good_since.is_none() {
            self.good_since = Some(now);
        }
    }

    pub fn gnss_fix(&mut self, now: u64) {
        self.last_fix = Some(now);
    }

    /// The control loop's deadline has gone by without it. Stops at once, which [`Supervisor::update`] will say.
    pub fn loop_late(&mut self) {
        self.causes = self.causes.with(Causes::LOOP_LATE, true);
        self.enter_stop();
    }

    /// The pilot's disarmed, so that once everything's well it can fly again when armed.
    pub fn disarm(&mut self) {
        self.disarmed = true;
    }

    /// Armed again. Only after a disarm, and with nothing wrong, does this end a stop.
    pub fn arm(&mut self, now: u64) -> bool {
        self.update(now);
        if self.stage == Stage::Stopped && self.disarmed && self.causes.is_empty() {
            self.stage = Stage::Normal;
            self.disarmed = false;
            return true;
        }
        self.stage == Stage::Normal && !self.disarmed
    }

    fn enter_stop(&mut self) {
        if self.stage != Stage::Stopped {
            if self.stage == Stage::Normal {
                self.entered += 1;
            }
            self.stage = Stage::Stopped;
        }
    }

    /// Works out where it should be at `now`, and says what to do.
    pub fn update(&mut self, now: u64) -> Status {
        let rc_lost = self
            .last_rc
            .is_none_or(|last| now.saturating_sub(last) > self.config.rc_timeout_ms);
        if rc_lost {
            self.good_since = None;
        }
        self.causes = self.causes.with(Causes::RC_LOST, rc_lost);
        if let Some(timeout) = self.config.gnss_timeout_ms {
            let lost = self.last_fix.is_none_or(|last| now.saturating_sub(last) > timeout);
            self.causes = self.causes.with(Causes::GNSS_LOST, lost);
        }
        let link_bad = self.causes.contains(Causes::RC_LOST) || self.causes.contains(Causes::RC_FAILSAFE);
        let recovered = !link_bad
            && self
                .good_since
                .is_some_and(|since| now.saturating_sub(since) >= self.config.recover_ms)
            && !self.causes.contains(Causes::GNSS_LOST);
        self.stage = match self.stage {
            Stage::Normal if self.causes.contains(Causes::LOOP_LATE) => {
                self.entered += 1;
                Stage::Stopped
            }
            Stage::Normal if !self.causes.is_empty() => {
                self.entered += 1;
                Stage::Hold { since: now }
            }
            Stage::Hold { .. } | Stage::Land { .. } if self.causes.contains(Causes::LOOP_LATE) => Stage::Stopped,
            Stage::Hold { .. } if recovered => Stage::Normal,
            Stage::Hold { since } if now.saturating_sub(since) >= self.config.hold_ms => Stage::Land { since: now },
            // Once landing, it lands: a link that comes back now is too late to trust.
            Stage::Land { since } if now.saturating_sub(since) >= self.config.land_ms => Stage::Stopped,
            stage => stage,
        };
        Status {
            action: self.action(),
            causes: self.causes,
            entered: self.entered,
        }
    }

    fn action(&self) -> Action {
        match self.stage {
            Stage::Normal => Action::Fly,
            Stage::Hold { .. } => Action::Hold {
                throttle: self.config.hover_throttle,
            },
            Stage::Land { .. } => Action::Land {
                throttle: self.config.land_throttle,
            },
            Stage::Stopped => Action::Stop,
        }
    }

    /// What to do now, without moving on: for a handler that has no clock, after [`Supervisor::loop_late`].
    pub fn action_now(&self) -> Action {
        self.action()
    }

    /// Clears a late loop, once whoever's in charge has dealt with it. It still has to be disarmed and armed.
    pub fn loop_recovered(&mut self) {
        self.causes = self.causes.with(Causes::LOOP_LATE, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: Config = Config {
        rc_timeout_ms: 100,
        gnss_timeout_ms: None,
        hold_ms: 1000,
        land_ms: 2000,
        recover_ms: 300,
        hover_throttle: 500,
        land_throttle: 350,
    };

    /// Frames every 20 ms from `from` to `to`.
    fn frames(supervisor: &mut Supervisor, from: u64, to: u64) -> Status {
        let mut status = supervisor.update(from);
        let mut now = from;
        while now <= to {
            supervisor.rc_frame(now, false);
            status = supervisor.update(now);
            now += 20;
        }
        status
    }

    fn flying() -> Supervisor {
        let mut supervisor = Supervisor::new(CONFIG);
        frames(&mut supervisor, 0, 400);
        assert!(supervisor.arm(400));
        assert_eq!(supervisor.update(400).action, Action::Fly);
        supervisor
    }

    #[test]
    fn it_starts_stopped_and_arms_only_once_the_link_is_good() {
        let mut supervisor = Supervisor::new(CONFIG);
        assert_eq!(supervisor.update(0).action, Action::Stop);
        assert!(!supervisor.arm(0));
        supervisor.rc_frame(10, false);
        assert!(supervisor.arm(10));
        assert_eq!(supervisor.update(20).action, Action::Fly);
    }

    #[test]
    fn a_lost_link_holds_then_lands_then_stops() {
        let mut supervisor = flying();
        assert_eq!(supervisor.update(500).action, Action::Fly);
        let status = supervisor.update(501);
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        assert!(status.causes.contains(Causes::RC_LOST));
        assert_eq!(status.entered, 1);
        assert_eq!(supervisor.update(1500).action, Action::Hold { throttle: 500 });
        assert_eq!(supervisor.update(1501).action, Action::Land { throttle: 350 });
        assert_eq!(supervisor.update(3500).action, Action::Land { throttle: 350 });
        assert_eq!(supervisor.update(3501).action, Action::Stop);
        assert_eq!(supervisor.update(100_000).action, Action::Stop);
    }

    #[test]
    fn a_glitch_recovers_but_only_after_good_frames_for_long_enough() {
        let mut supervisor = flying();
        assert_eq!(supervisor.update(600).action, Action::Hold { throttle: 500 });
        // One frame isn't enough, and neither is less than recover_ms of them.
        let status = frames(&mut supervisor, 620, 900);
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        let status = frames(&mut supervisor, 920, 940);
        assert_eq!(status.action, Action::Fly);
        assert_eq!(status.entered, 1);
    }

    #[test]
    fn a_link_back_while_landing_is_too_late() {
        let mut supervisor = flying();
        supervisor.update(600);
        assert_eq!(supervisor.update(1700).action, Action::Land { throttle: 350 });
        let status = frames(&mut supervisor, 1720, 3800);
        assert_eq!(status.action, Action::Stop);
    }

    #[test]
    fn the_receivers_flag_is_a_lost_link_whatever_comes() {
        let mut supervisor = flying();
        supervisor.rc_frame(420, true);
        let status = supervisor.update(420);
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        assert!(status.causes.contains(Causes::RC_FAILSAFE));
        // Frames that are on time but say failsafe keep it there, past where it would otherwise recover.
        for now in (440..1400).step_by(20) {
            supervisor.rc_frame(now, true);
            assert_ne!(supervisor.update(now).action, Action::Fly, "{now}");
        }
        assert_eq!(supervisor.update(1440).action, Action::Land { throttle: 350 });
    }

    #[test]
    fn a_late_loop_stops_at_once_and_stays_stopped_until_disarmed_and_armed() {
        let mut supervisor = flying();
        supervisor.loop_late();
        assert_eq!(supervisor.action_now(), Action::Stop);
        let status = frames(&mut supervisor, 420, 2000);
        assert_eq!(status.action, Action::Stop);
        assert!(status.causes.contains(Causes::LOOP_LATE));
        supervisor.loop_recovered();
        // Still stopped: it was armed when it stopped.
        assert!(!supervisor.arm(2000));
        supervisor.disarm();
        assert!(supervisor.arm(2000));
        assert_eq!(supervisor.update(2010).action, Action::Fly);
    }

    #[test]
    fn stopping_after_a_lost_link_also_needs_a_disarm() {
        let mut supervisor = flying();
        // A stage at a time, however late it's asked.
        assert_eq!(supervisor.update(3600).action, Action::Hold { throttle: 500 });
        assert_eq!(supervisor.update(4600).action, Action::Land { throttle: 350 });
        assert_eq!(supervisor.update(6600).action, Action::Stop);
        frames(&mut supervisor, 7000, 8000);
        assert!(!supervisor.arm(8000));
        supervisor.disarm();
        assert!(supervisor.arm(8000));
    }

    #[test]
    fn gnss_counts_only_when_its_needed() {
        let mut supervisor = flying();
        frames(&mut supervisor, 420, 5000);
        assert_eq!(supervisor.update(5000).action, Action::Fly);

        let mut supervisor = Supervisor::new(Config {
            gnss_timeout_ms: Some(1000),
            ..CONFIG
        });
        supervisor.gnss_fix(0);
        frames(&mut supervisor, 0, 400);
        assert!(supervisor.arm(400));
        supervisor.gnss_fix(900);
        assert_eq!(frames(&mut supervisor, 420, 1900).action, Action::Fly);
        let status = frames(&mut supervisor, 1920, 1920);
        assert_eq!(status.action, Action::Hold { throttle: 500 });
        assert!(status.causes.contains(Causes::GNSS_LOST));
        assert!(!status.causes.contains(Causes::RC_LOST));
        // A fix again, with the link good all along, and it recovers.
        supervisor.gnss_fix(1940);
        assert_eq!(frames(&mut supervisor, 1940, 1960).action, Action::Fly);
    }

    #[test]
    fn causes_are_bits() {
        assert!(
            Causes::RC_LOST
                .with(Causes::LOOP_LATE, true)
                .contains(Causes::LOOP_LATE)
        );
        assert!(!Causes::NONE.contains(Causes::NONE));
        assert_eq!(Causes::GNSS_LOST.bits(), 4);
    }
}
