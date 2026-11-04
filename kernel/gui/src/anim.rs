//! Animations: a property of a widget going from one value to another over a time, along a path. A screen steps
//! them when it's told the time, which in an image is the kernel's tick, by `hermes::gui`.

/// What changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prop {
    /// A slider's or bar's value.
    Value,
    /// Its place in its parent, which lays it out again.
    X,
    Y,
}

/// How it gets there, as LVGL's paths: in thousandths of the way, by thousandths of the time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Path {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    /// All at once, at the end.
    Step,
}

/// Fixed point for paths: 1024 is all of it.
const ONE: i64 = 1024;

impl Path {
    /// How far along at `t` of the time, both out of 1024.
    pub fn progress(self, t: i64) -> i64 {
        let t = t.clamp(0, ONE);
        match self {
            Path::Linear => t,
            Path::EaseIn => t * t / ONE,
            Path::EaseOut => ONE - (ONE - t) * (ONE - t) / ONE,
            Path::EaseInOut if t < ONE / 2 => 2 * t * t / ONE,
            Path::EaseInOut => ONE - 2 * (ONE - t) * (ONE - t) / ONE,
            Path::Step if t < ONE => 0,
            Path::Step => ONE,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Anim {
    pub target: u8,
    pub prop: Prop,
    pub from: i32,
    pub to: i32,
    /// In milliseconds of the clock it's stepped by. `None` until it's first stepped, which is when it starts.
    pub start: Option<u64>,
    pub duration_ms: u32,
    pub path: Path,
    /// Back to `from` after reaching `to`, and so on, for ever.
    pub ping_pong: bool,
}

impl Anim {
    pub const fn new(target: u8, prop: Prop, from: i32, to: i32, duration_ms: u32) -> Self {
        Anim {
            target,
            prop,
            from,
            to,
            start: None,
            duration_ms,
            path: Path::Linear,
            ping_pong: false,
        }
    }

    pub const fn path(mut self, path: Path) -> Self {
        self.path = path;
        self
    }

    pub const fn ping_pong(mut self) -> Self {
        self.ping_pong = true;
        self
    }

    /// Its value at `now`, and whether it's finished.
    pub fn value_at(&mut self, now: u64) -> (i32, bool) {
        let start = *self.start.get_or_insert(now);
        let elapsed = now.saturating_sub(start);
        let duration = u64::from(self.duration_ms.max(1));
        let (t, done) = if self.ping_pong {
            let lap = elapsed % (2 * duration);
            let t = if lap < duration { lap } else { 2 * duration - lap };
            (t, false)
        } else {
            (elapsed.min(duration), elapsed >= duration)
        };
        let t = (t as i64 * ONE / duration as i64).clamp(0, ONE);
        let progress = self.path.progress(t);
        let span = i64::from(self.to) - i64::from(self.from);
        (self.from + (span * progress / ONE) as i32, done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_start_at_nothing_and_end_at_all_of_it() {
        for path in [Path::Linear, Path::EaseIn, Path::EaseOut, Path::EaseInOut, Path::Step] {
            assert_eq!(path.progress(0), 0, "{path:?}");
            assert_eq!(path.progress(ONE), ONE, "{path:?}");
            // And never go back.
            for t in 1..=ONE {
                assert!(path.progress(t) >= path.progress(t - 1));
            }
        }
        assert!(Path::EaseIn.progress(ONE / 4) < ONE / 4);
        assert!(Path::EaseOut.progress(ONE / 4) > ONE / 4);
        assert_eq!(Path::EaseInOut.progress(ONE / 2), ONE / 2);
    }

    #[test]
    fn an_animation_starts_when_first_stepped_and_ends_on_its_value() {
        let mut anim = Anim::new(0, Prop::Value, 10, 30, 100);
        assert_eq!(anim.value_at(1000), (10, false));
        assert_eq!(anim.value_at(1050), (20, false));
        assert_eq!(anim.value_at(1100), (30, true));
        assert_eq!(anim.value_at(5000), (30, true));
    }

    #[test]
    fn ping_pong_comes_back_and_never_ends() {
        let mut anim = Anim::new(0, Prop::X, 0, 100, 100).ping_pong();
        anim.value_at(0);
        assert_eq!(anim.value_at(100), (100, false));
        assert_eq!(anim.value_at(150), (50, false));
        assert_eq!(anim.value_at(200), (0, false));
        assert_eq!(anim.value_at(10_025), (25, false));
    }
}
