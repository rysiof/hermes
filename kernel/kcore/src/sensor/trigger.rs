//! Triggers, as Zephyr's `sensor_trigger`: something a part raises its interrupt line for, such as new
//! data or a threshold crossed, which somebody wants told of.
//!
//! A part says which it has and turns them on and off through `transport::RegisterPart`. The driver in
//! `hermes_drivers::sensor` takes the line's interrupt, notes when it came, and defers the rest to a
//! thread, where the part is asked what it was and each `TriggerSink` that wanted it is told. Nothing
//! but the note and the deferring happens in the interrupt handler, as the part is on a bus.

use super::{Channel, Sensor};

/// What a part can raise its interrupt line for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerKind {
    /// A new sample is in its output registers.
    DataReady,
    /// A channel has gone past `Attribute::UpperThreshold`.
    Threshold,
    /// It's moved, by its own reckoning.
    Motion,
    /// Its FIFO has as many samples as it was asked to batch.
    FifoWatermark,
    /// Its FIFO is full, and the next sample loses one.
    FifoFull,
}

impl TriggerKind {
    pub const ALL: [TriggerKind; 5] = [
        TriggerKind::DataReady,
        TriggerKind::Threshold,
        TriggerKind::Motion,
        TriggerKind::FifoWatermark,
        TriggerKind::FifoFull,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A trigger and the channel it's about, as Zephyr's pair of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Trigger {
    pub kind: TriggerKind,
    pub channel: Channel,
}

impl Trigger {
    pub const fn new(kind: TriggerKind, channel: Channel) -> Self {
        Self { kind, channel }
    }
}

/// Some of the kinds, as a set.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TriggerSet(u8);

impl TriggerSet {
    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn with(self, kind: TriggerKind) -> Self {
        Self(self.0 | kind.bit())
    }

    pub const fn without(self, kind: TriggerKind) -> Self {
        Self(self.0 & !kind.bit())
    }

    pub const fn contains(self, kind: TriggerKind) -> bool {
        self.0 & kind.bit() != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub fn iter(self) -> impl Iterator<Item = TriggerKind> {
        TriggerKind::ALL.into_iter().filter(move |kind| self.contains(*kind))
    }
}

/// What a sink is told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TriggerEvent {
    pub trigger: Trigger,
    /// When the interrupt came, in nanoseconds of uptime, at the resolution of the kernel's clock.
    pub timestamp_ns: u64,
}

/// Who wants to know. It's told in a thread, the system work queue's, and so shouldn't take long:
/// what's slow belongs in a thread of its own that this wakes, as `hermes::sensor::Stream` does.
pub trait TriggerSink: Sync {
    fn triggered(&'static self, sensor: &'static dyn Sensor, event: TriggerEvent);
}

/// A plain function as a sink, for a static: `static ON_DATA: Handler = Handler(on_data);`.
pub struct Handler(pub fn(&'static dyn Sensor, TriggerEvent));

impl TriggerSink for Handler {
    fn triggered(&'static self, sensor: &'static dyn Sensor, event: TriggerEvent) {
        (self.0)(sensor, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_holds_each_kind_apart() {
        let mut set = TriggerSet::empty();
        for (at, kind) in TriggerKind::ALL.into_iter().enumerate() {
            assert!(!set.contains(kind));
            set = set.with(kind);
            assert!(set.contains(kind));
            assert_eq!(set.iter().count(), at + 1);
        }
        let set = set.without(TriggerKind::Threshold);
        assert!(!set.contains(TriggerKind::Threshold));
        assert!(set.contains(TriggerKind::Motion));
        assert_eq!(
            set.intersect(TriggerSet::empty().with(TriggerKind::Motion))
                .iter()
                .collect::<std::vec::Vec<_>>(),
            [TriggerKind::Motion]
        );
    }
}
