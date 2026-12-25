//! Input, as Zephyr's subsystem has it: a device gives events of a type, a code and a value, in the numbers
//! Linux and virtio use. A report is finished by an event of type `EV_SYN`.

/// Why an input request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputError {
    /// Somebody else has it, and this caller can't wait.
    Busy,
    /// The hardware's stopped making sense.
    Device,
    /// All the places for a callback are taken.
    NoCallbackSlot,
}

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const KEY_A: u16 = 30;
pub const KEY_B: u16 = 48;
pub const KEY_POWER: u16 = 116;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_WHEEL: u16 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub const fn key(code: u16, pressed: bool) -> Self {
        Self {
            kind: EV_KEY,
            code,
            value: pressed as i32,
        }
    }

    pub const fn sync() -> Self {
        Self {
            kind: EV_SYN,
            code: 0,
            value: 0,
        }
    }

    pub const fn is_sync(&self) -> bool {
        self.kind == EV_SYN
    }

    /// As they're laid out on virtio and in Linux, little endian.
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        Self {
            kind: u16::from_le_bytes([bytes[0], bytes[1]]),
            code: u16::from_le_bytes([bytes[2], bytes[3]]),
            value: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// Something that makes events. A device of this class has `&'static dyn InputDevice` as its `api`.
pub trait InputDevice: Sync {
    /// The next event, if there's one. A device with its own interrupt queues them for this.
    fn next_event(&self) -> Result<Option<Event>, InputError>;
}

/// A little ring of events, for what makes them in an interrupt and gives them up later. The newest are
/// what's lost if it's full, as a press then lost release is the same as a press.
pub struct EventRing<const N: usize> {
    events: [Event; N],
    head: usize,
    count: usize,
    dropped: u32,
}

impl<const N: usize> EventRing<N> {
    pub const fn new() -> Self {
        Self {
            events: [Event::sync(); N],
            head: 0,
            count: 0,
            dropped: 0,
        }
    }

    pub fn push(&mut self, event: Event) {
        if self.count == N {
            self.dropped += 1;
            return;
        }
        self.events[(self.head + self.count) % N] = event;
        self.count += 1;
    }

    pub fn pop(&mut self) -> Option<Event> {
        if self.count == 0 {
            return None;
        }
        let event = self.events[self.head];
        self.head = (self.head + 1) % N;
        self.count -= 1;
        Some(event)
    }

    pub const fn dropped(&self) -> u32 {
        self.dropped
    }
}

impl<const N: usize> Default for EventRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_comes_from_its_bytes() {
        let event = Event::from_bytes([1, 0, 30, 0, 1, 0, 0, 0]);
        assert_eq!(event, Event::key(KEY_A, true));
        assert_eq!(Event::from_bytes([2, 0, 1, 0, 0xff, 0xff, 0xff, 0xff]).value, -1);
    }

    #[test]
    fn a_ring_keeps_order_and_counts_what_it_lost() {
        let mut ring = EventRing::<2>::new();
        ring.push(Event::key(1, true));
        ring.push(Event::key(2, true));
        ring.push(Event::key(3, true));
        assert_eq!(ring.dropped(), 1);
        assert_eq!(ring.pop().unwrap().code, 1);
        ring.push(Event::key(4, true));
        assert_eq!(ring.pop().unwrap().code, 2);
        assert_eq!(ring.pop().unwrap().code, 4);
        assert_eq!(ring.pop(), None);
    }
}
