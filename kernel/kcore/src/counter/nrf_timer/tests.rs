use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::vec::Vec;

/// The part: a count that goes on only while started, within its width; a compare's event as the count gets to
/// it, the short clearing the count on the next tick, as the silicon holds it at CC for one; a capture writing
/// the count into CC. With `same_tick_clear`, QEMU's `nrf51_timer`, which clears in the tick the count gets
/// there. `per_read` ticks go by on every capture, as time does between the driver's looks.
#[derive(Default)]
struct Model {
    count: u32,
    same_tick_clear: bool,
    clear_next: bool,
    running: bool,
    bitmode: u32,
    prescaler: u32,
    cc: [u32; 4],
    events: [u32; 4],
    shorts: u32,
    inten: u32,
    per_read: u32,
    writes: Vec<(usize, u32)>,
}

impl Model {
    fn width(&self) -> u32 {
        [16, 8, 24, 32][self.bitmode as usize]
    }

    fn tick(&mut self, ticks: u32) {
        if !self.running {
            return;
        }
        for _ in 0..ticks {
            // The clear the short asked for, a tick on, which is no count, and no compare's.
            if self.clear_next {
                self.clear_next = false;
                self.count = 0;
                continue;
            }
            self.count = if self.width() == 32 {
                self.count.wrapping_add(1)
            } else {
                (self.count + 1) % (1 << self.width())
            };
            for channel in 0..4 {
                if self.count == self.cc[channel] {
                    self.events[channel] = 1;
                    if self.shorts & 1 << channel != 0 {
                        if self.same_tick_clear {
                            self.count = 0;
                        } else {
                            self.clear_next = true;
                        }
                    }
                }
            }
        }
    }

    fn interrupting(&self) -> bool {
        (0..4).any(|channel| self.events[channel] != 0 && self.inten & 1 << (16 + channel) != 0)
    }
}

#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Model>>);

impl Shared {
    fn tick(&self, ticks: u32) {
        self.0.borrow_mut().tick(ticks);
    }

    fn model(&self) -> std::cell::Ref<'_, Model> {
        self.0.borrow()
    }
}

impl Regs for Shared {
    fn read(&mut self, offset: usize) -> u32 {
        let model = self.0.borrow();
        match offset {
            0x140..=0x14c => model.events[(offset - EVENTS_COMPARE0) / 4],
            0x540..=0x54c => model.cc[(offset - CC0) / 4],
            _ => panic!("read of {offset:#x}"),
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        model.writes.push((offset, value));
        match offset {
            TASKS_START => model.running = true,
            TASKS_STOP => model.running = false,
            TASKS_CLEAR => {
                model.count = 0;
                model.clear_next = false;
            }
            0x040..=0x04c => {
                let per_read = model.per_read;
                model.tick(per_read);
                let count = model.count;
                model.cc[(offset - TASKS_CAPTURE0) / 4] = count;
            }
            0x140..=0x14c => model.events[(offset - EVENTS_COMPARE0) / 4] = value,
            SHORTS => model.shorts = value,
            INTENSET => model.inten |= value,
            INTENCLR => model.inten &= !value,
            MODE => assert_eq!(value, MODE_TIMER),
            BITMODE => model.bitmode = value,
            PRESCALER => model.prescaler = value,
            0x540..=0x54c => model.cc[(offset - CC0) / 4] = value,
            _ => panic!("write of {offset:#x}"),
        }
    }
}

fn timer(bits: u32) -> (Shared, NrfTimer<Shared>) {
    variant(bits, false)
}

/// The silicon's timer, or with `qemu` QEMU's, each driven as its node says.
fn variant(bits: u32, qemu: bool) -> (Shared, NrfTimer<Shared>) {
    let shared = Shared::default();
    shared.0.borrow_mut().same_tick_clear = qemu;
    let mut timer = NrfTimer::new(shared.clone(), bits, 9, qemu);
    timer.init();
    (shared, timer)
}

#[test]
fn it_starts_stopped_cleared_and_at_its_widest_with_only_the_wrap_to_interrupt_for() {
    let shared = Shared::default();
    {
        let mut model = shared.0.borrow_mut();
        model.count = 1234;
        model.running = true;
        model.inten = u32::MAX;
    }
    let mut sixteen = NrfTimer::new(shared.clone(), 16, 9, false);
    sixteen.init();
    assert_eq!(sixteen.frequency(), 31_250);
    assert_eq!(sixteen.top(), 0xffff);
    let model = shared.model();
    assert!(!model.running);
    assert_eq!(model.count, 0);
    assert_eq!(model.bitmode, 0);
    assert_eq!(model.prescaler, 9);
    // The top at CC3 with its short, as Zephyr's: the silicon holds the count there a tick, then clears it.
    assert_eq!(model.cc[TOP], 0xffff);
    assert_eq!(model.shorts, 1 << TOP);
    assert_eq!(model.inten, 1 << (16 + TOP));
    drop(model);
    let (shared, timer) = timer(32);
    assert_eq!(timer.top(), u32::MAX);
    assert_eq!(shared.model().bitmode, 3);
}

#[test]
fn it_counts_only_while_started_and_is_read_by_a_capture() {
    let (shared, mut timer) = timer(16);
    timer.start();
    shared.tick(100);
    assert_eq!(timer.read(), 100);
    timer.stop();
    shared.tick(100);
    assert_eq!(timer.read(), 100);
}

#[test]
fn a_top_wraps_the_count_says_so_and_starts_from_zero() {
    for qemu in [false, true] {
        a_top_wraps(qemu);
    }
}

fn a_top_wraps(qemu: bool) {
    let (shared, mut timer) = variant(16, qemu);
    timer.start();
    shared.tick(10);
    assert_eq!(timer.set_top(0), Err(CounterError::Invalid));
    assert_eq!(timer.set_top(0x1_0000), Err(CounterError::Invalid));
    timer.set_top(99).unwrap();
    assert_eq!(timer.read(), 0);
    let cc = if qemu { 100 } else { 99 };
    assert_eq!((shared.model().cc[TOP], shared.model().shorts), (cc, 1 << TOP));
    shared.tick(99);
    assert_eq!(timer.read(), 99, "the top is the last count before the wrap");
    // The silicon's event comes as the count gets to the top; QEMU's as it clears.
    assert_eq!(shared.model().interrupting(), !qemu);
    shared.tick(1);
    assert!(shared.model().interrupting());
    assert_eq!(timer.read(), 0);
    timer.set_top(99).unwrap();
    assert_eq!(
        timer.take_events(),
        Events::default(),
        "a new top forgets a wrap before it"
    );
    shared.tick(150);
    assert_eq!(timer.read(), 50);
    assert_eq!(
        timer.take_events(),
        Events {
            wrapped: true,
            alarm: false
        }
    );
    assert!(!shared.model().interrupting());
}

#[test]
fn an_alarm_rings_once_so_many_ticks_on_round_the_top() {
    for qemu in [false, true] {
        an_alarm_rings_once(qemu);
    }
}

fn an_alarm_rings_once(qemu: bool) {
    let (shared, mut timer) = variant(16, qemu);
    timer.set_top(999).unwrap();
    timer.start();
    shared.tick(900);
    // At 900, 300 on is 200 after the wrap.
    timer.set_alarm(300).unwrap();
    assert_eq!(timer.set_alarm(1), Err(CounterError::Busy));
    assert_eq!(shared.model().cc[ALARM], 200);
    shared.tick(299);
    assert_eq!(shared.model().events[ALARM], 0);
    shared.tick(1);
    assert!(shared.model().interrupting());
    let events = timer.take_events();
    assert!(events.alarm && events.wrapped);
    assert!(!timer.alarm_set());
    shared.tick(1000);
    // Round again, the alarm's compare comes up, but it isn't asked to interrupt any more.
    assert_eq!(shared.model().events[ALARM], 1);
    assert_eq!(shared.model().inten & 1 << 16, 0);
    assert!(!timer.take_events().alarm);
}

#[test]
fn the_whole_width_wraps_and_says_so() {
    for qemu in [false, true] {
        let (shared, mut timer) = variant(16, qemu);
        timer.start();
        shared.tick(0xffff);
        assert_eq!(timer.read(), 0xffff);
        assert_eq!(shared.model().interrupting(), !qemu);
        shared.tick(1);
        assert_eq!(timer.read(), 0);
        assert!(timer.take_events().wrapped);
        // And back to it from a shorter top: QEMU's by going over to zero, with no short.
        timer.set_top(10).unwrap();
        timer.set_top(0xffff).unwrap();
        let expected = if qemu { (0, 0) } else { (0xffff, 1 << TOP) };
        assert_eq!((shared.model().cc[TOP], shared.model().shorts), expected);
    }
}

#[test]
fn bad_alarms_are_refused() {
    let (_shared, mut timer) = timer(16);
    assert_eq!(timer.set_alarm(0), Err(CounterError::Invalid));
    assert_eq!(timer.set_alarm(0x1_0000), Err(CounterError::Invalid));
    timer.set_alarm(0xffff).unwrap();
    assert_eq!(timer.set_top(100), Err(CounterError::Busy));
    timer.cancel_alarm();
    timer.set_top(100).unwrap();
    assert_eq!(timer.set_alarm(101), Err(CounterError::Invalid));
}

#[test]
fn an_alarm_the_count_got_to_first_is_late_and_never_early() {
    let (shared, mut timer) = timer(16);
    timer.start();
    // Ten ticks go by on each look, more than the alarm's two.
    shared.0.borrow_mut().per_read = 10;
    let before = timer.read();
    timer.set_alarm(2).unwrap();
    let (target, count) = (shared.model().cc[ALARM], shared.model().count);
    assert!(target > count, "{target} is behind the count, {count}");
    assert!(target - before >= 2);
    shared.0.borrow_mut().per_read = 0;
    shared.tick(target - count);
    assert!(shared.model().interrupting());
}

#[test]
fn an_alarm_on_the_wrap_is_a_tick_after_it_as_zero_is_never_counted_to() {
    for qemu in [false, true] {
        let (shared, mut timer) = variant(16, qemu);
        timer.set_top(99).unwrap();
        timer.start();
        shared.tick(50);
        timer.set_alarm(50).unwrap();
        assert_eq!(shared.model().cc[ALARM], 1);
        shared.tick(50);
        assert_eq!(shared.model().events[ALARM], 0);
        shared.tick(1);
        assert_eq!(shared.model().events[ALARM], 1);
    }
}

#[test]
fn a_cancelled_alarm_leaves_nothing_and_its_old_event_is_nothing() {
    let (shared, mut timer) = timer(16);
    timer.start();
    timer.set_alarm(10).unwrap();
    timer.cancel_alarm();
    shared.tick(10);
    assert!(!shared.model().interrupting());
    assert_eq!(timer.take_events(), Events::default());
    assert_eq!(shared.model().events[ALARM], 0);
}
