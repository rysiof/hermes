//! Zephyr's Common Trace Format events, as `subsys/tracing/ctf` lays them out and its TSDL file,
//! `subsys/tracing/ctf/tsdl/metadata`, describes them: so that what a Hermes image traces is read by the
//! same metadata, and by Babeltrace, as a Zephyr image's would be.
//!
//! Each event is a CTF packet of its own, as Zephyr's has been since its "tracing: ctf: Use packets"
//! (11bb2dc414e), packed, little-endian, with no padding: the packet header's `uint16_t stream_id`, 0; the
//! packet context's `uint16_t packet_size`, the whole packet's length in bits, as CTF counts it; the event
//! header, a timestamp in nanoseconds (`uint64_t`, with `CONFIG_TRACING_CTF_TIMESTAMP`, which is always on
//! here) and the event's id (`uint16_t`); then its fields. A thread's or an event's name is a
//! `ctf_bounded_string_t name[20]`: twenty bytes, the name cut short to nineteen and the rest zeros, so it
//! always ends.
//!
//! Only the events Hermes has hooks for are here. Their ids are Zephyr's, from `ctf_top.h`.

/// Event ids, from Zephyr's `ctf_top.h` and the metadata.
pub mod id {
    pub const THREAD_SWITCHED_OUT: u16 = 0x10;
    pub const THREAD_SWITCHED_IN: u16 = 0x11;
    pub const ISR_ENTER: u16 = 0x1B;
    pub const ISR_EXIT: u16 = 0x1C;
    pub const SEMAPHORE_GIVE_ENTER: u16 = 0x22;
    pub const SEMAPHORE_GIVE_EXIT: u16 = 0x23;
    pub const SEMAPHORE_TAKE_ENTER: u16 = 0x24;
    pub const SEMAPHORE_TAKE_EXIT: u16 = 0x26;
    pub const MUTEX_LOCK_ENTER: u16 = 0x29;
    pub const MUTEX_LOCK_EXIT: u16 = 0x2B;
    pub const MUTEX_UNLOCK_ENTER: u16 = 0x2C;
    pub const MUTEX_UNLOCK_EXIT: u16 = 0x2D;
    pub const NAMED_EVENT: u16 = 0x62;
}

/// `CTF_MAX_STRING_LEN`: how long a name field is.
pub const NAME_LEN: usize = 20;
/// The packet's header and context: stream id and packet size.
pub const PACKET_LEN: usize = 2 + 2;
/// The packet's and the event's headers: stream id, packet size, timestamp and id.
pub const HEADER_LEN: usize = PACKET_LEN + 8 + 2;
/// The longest event here, a named event's: the header, a name and two words.
pub const MAX_EVENT: usize = HEADER_LEN + NAME_LEN + 4 + 4;

/// Zephyr's `K_TICKS_FOREVER`, as a timeout field says it.
pub const TIMEOUT_FOREVER: u32 = u32::MAX;
/// `-EBUSY`, what Zephyr's `k_sem_take` and `k_mutex_lock` say for nothing there with `K_NO_WAIT`.
pub const EBUSY: i32 = -16;
/// `-EAGAIN`, for a wait that timed out.
pub const EAGAIN: i32 = -11;
/// `-EPERM`, for unlocking a mutex that isn't held by the caller.
pub const EPERM: i32 = -1;
/// `-EINVAL`, for anything else that failed.
pub const EINVAL: i32 = -22;

/// What happened, with what Zephyr's event says about it. An object is a number of its own, Zephyr's
/// being its address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event<'a> {
    ThreadSwitchedOut { thread: u32, name: &'a [u8] },
    ThreadSwitchedIn { thread: u32, name: &'a [u8] },
    IsrEnter,
    IsrExit,
    SemaphoreGiveEnter { sem: u32 },
    SemaphoreGiveExit { sem: u32 },
    SemaphoreTakeEnter { sem: u32, timeout: u32 },
    SemaphoreTakeExit { sem: u32, timeout: u32, ret: i32 },
    MutexLockEnter { mutex: u32, timeout: u32 },
    MutexLockExit { mutex: u32, timeout: u32, ret: i32 },
    MutexUnlockEnter { mutex: u32 },
    MutexUnlockExit { mutex: u32, ret: i32 },
    Named { name: &'a [u8], arg0: u32, arg1: u32 },
}

struct Cursor<'b> {
    out: &'b mut [u8; MAX_EVENT],
    at: usize,
}

impl Cursor<'_> {
    fn put(&mut self, bytes: &[u8]) {
        self.out[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    fn word(&mut self, value: u32) {
        self.put(&value.to_le_bytes());
    }

    fn name(&mut self, name: &[u8]) {
        let mut field = [0u8; NAME_LEN];
        let kept = name.len().min(NAME_LEN - 1);
        field[..kept].copy_from_slice(&name[..kept]);
        self.put(&field);
    }
}

impl Event<'_> {
    pub const fn id(&self) -> u16 {
        match self {
            Event::ThreadSwitchedOut { .. } => id::THREAD_SWITCHED_OUT,
            Event::ThreadSwitchedIn { .. } => id::THREAD_SWITCHED_IN,
            Event::IsrEnter => id::ISR_ENTER,
            Event::IsrExit => id::ISR_EXIT,
            Event::SemaphoreGiveEnter { .. } => id::SEMAPHORE_GIVE_ENTER,
            Event::SemaphoreGiveExit { .. } => id::SEMAPHORE_GIVE_EXIT,
            Event::SemaphoreTakeEnter { .. } => id::SEMAPHORE_TAKE_ENTER,
            Event::SemaphoreTakeExit { .. } => id::SEMAPHORE_TAKE_EXIT,
            Event::MutexLockEnter { .. } => id::MUTEX_LOCK_ENTER,
            Event::MutexLockExit { .. } => id::MUTEX_LOCK_EXIT,
            Event::MutexUnlockEnter { .. } => id::MUTEX_UNLOCK_ENTER,
            Event::MutexUnlockExit { .. } => id::MUTEX_UNLOCK_EXIT,
            Event::Named { .. } => id::NAMED_EVENT,
        }
    }

    /// Lays it out at `timestamp` nanoseconds into `out`, saying how many bytes that took.
    pub fn encode(&self, timestamp: u64, out: &mut [u8; MAX_EVENT]) -> usize {
        let mut cursor = Cursor { out, at: PACKET_LEN };
        cursor.put(&timestamp.to_le_bytes());
        cursor.put(&self.id().to_le_bytes());
        match *self {
            Event::ThreadSwitchedOut { thread, name } | Event::ThreadSwitchedIn { thread, name } => {
                cursor.word(thread);
                cursor.name(name);
            }
            Event::IsrEnter | Event::IsrExit => {}
            Event::SemaphoreGiveEnter { sem: object }
            | Event::SemaphoreGiveExit { sem: object }
            | Event::MutexUnlockEnter { mutex: object } => cursor.word(object),
            Event::SemaphoreTakeEnter { sem: object, timeout } | Event::MutexLockEnter { mutex: object, timeout } => {
                cursor.word(object);
                cursor.word(timeout);
            }
            Event::SemaphoreTakeExit {
                sem: object,
                timeout,
                ret,
            }
            | Event::MutexLockExit {
                mutex: object,
                timeout,
                ret,
            } => {
                cursor.word(object);
                cursor.word(timeout);
                cursor.word(ret as u32);
            }
            Event::MutexUnlockExit { mutex, ret } => {
                cursor.word(mutex);
                cursor.word(ret as u32);
            }
            Event::Named { name, arg0, arg1 } => {
                cursor.name(name);
                cursor.word(arg0);
                cursor.word(arg1);
            }
        }
        let length = cursor.at;
        // Stream 0, and the packet's size in bits, which the longest event's 42 bytes are well within.
        cursor.out[0..2].copy_from_slice(&0u16.to_le_bytes());
        cursor.out[2..4].copy_from_slice(&((length * 8) as u16).to_le_bytes());
        length
    }
}

/// Zephyr's RAM backend, `tracing_backend_ram.c`: events go in one after another until the next doesn't
/// fit, and then nothing more does, so what's there is the start of the trace and never a torn event.
pub struct RamBuffer<const N: usize> {
    bytes: [u8; N],
    len: usize,
    full: bool,
}

impl<const N: usize> RamBuffer<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
            full: false,
        }
    }

    /// Takes all of `data` or, from the first time something doesn't fit, nothing.
    pub fn output(&mut self, data: &[u8]) {
        if self.full {
            return;
        }
        if self.len + data.len() > N {
            self.full = true;
            return;
        }
        self.bytes[self.len..self.len + data.len()].copy_from_slice(data);
        self.len += data.len();
    }

    /// What's been traced.
    pub fn contents(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Whether something's been turned away.
    pub const fn is_full(&self) -> bool {
        self.full
    }

    /// Starts again, empty, as Zephyr's backend does at its `init`.
    pub fn clear(&mut self) {
        self.bytes = [0; N];
        self.len = 0;
        self.full = false;
    }
}

impl<const N: usize> Default for RamBuffer<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn encoded(event: Event, timestamp: u64) -> Vec<u8> {
        let mut out = [0; MAX_EVENT];
        let len = event.encode(timestamp, &mut out);
        out[..len].to_vec()
    }

    #[test]
    fn a_switch_is_laid_out_as_zephyrs() {
        let bytes = encoded(
            Event::ThreadSwitchedIn {
                thread: 0x0403_0201,
                name: b"main",
            },
            0x1122_3344_5566_7788,
        );
        // Stream 0, 38 bytes as 304 bits, then the event.
        let mut want = vec![
            0, 0, 0x30, 0x01, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x11, 0x00, 1, 2, 3, 4,
        ];
        want.extend_from_slice(b"main");
        want.extend_from_slice(&[0; 16]);
        assert_eq!(bytes, want);
    }

    #[test]
    fn each_event_has_its_metadata_length() {
        // From the field lists in Zephyr's metadata.
        let cases: [(Event, usize); 13] = [
            (Event::ThreadSwitchedOut { thread: 1, name: b"" }, 24),
            (Event::ThreadSwitchedIn { thread: 1, name: b"" }, 24),
            (Event::IsrEnter, 0),
            (Event::IsrExit, 0),
            (Event::SemaphoreGiveEnter { sem: 1 }, 4),
            (Event::SemaphoreGiveExit { sem: 1 }, 4),
            (Event::SemaphoreTakeEnter { sem: 1, timeout: 2 }, 8),
            (
                Event::SemaphoreTakeExit {
                    sem: 1,
                    timeout: 2,
                    ret: -11,
                },
                12,
            ),
            (Event::MutexLockEnter { mutex: 1, timeout: 2 }, 8),
            (
                Event::MutexLockExit {
                    mutex: 1,
                    timeout: 2,
                    ret: 0,
                },
                12,
            ),
            (Event::MutexUnlockEnter { mutex: 1 }, 4),
            (Event::MutexUnlockExit { mutex: 1, ret: 0 }, 8),
            (
                Event::Named {
                    name: b"x",
                    arg0: 1,
                    arg1: 2,
                },
                28,
            ),
        ];
        for (event, fields) in cases {
            let bytes = encoded(event, 7);
            assert_eq!(bytes.len(), HEADER_LEN + fields, "{event:?}");
            assert_eq!(u16::from_le_bytes([bytes[12], bytes[13]]), event.id());
            assert_eq!(usize::from(u16::from_le_bytes([bytes[2], bytes[3]])), bytes.len() * 8);
            assert_eq!(&bytes[0..2], &[0, 0]);
        }
    }

    #[test]
    fn a_name_always_ends_within_its_field() {
        let bytes = encoded(
            Event::Named {
                name: b"a name of more than twenty bytes",
                arg0: 0xaabb_ccdd,
                arg1: (-1i32) as u32,
            },
            0,
        );
        assert_eq!(&bytes[14..33], b"a name of more than");
        assert_eq!(bytes[33], 0);
        assert_eq!(&bytes[34..38], &[0xdd, 0xcc, 0xbb, 0xaa]);
        assert_eq!(&bytes[38..42], &[0xff; 4]);
    }

    #[test]
    fn a_return_is_signed_twos_complement() {
        let bytes = encoded(
            Event::SemaphoreTakeExit {
                sem: 5,
                timeout: TIMEOUT_FOREVER,
                ret: EAGAIN,
            },
            0,
        );
        assert_eq!(&bytes[18..22], &[0xff; 4]);
        assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()), -11);
    }

    #[test]
    fn the_ram_buffer_keeps_the_start_and_never_part_of_an_event() {
        let mut ram = RamBuffer::<10>::new();
        ram.output(&[1, 2, 3, 4]);
        ram.output(&[5, 6, 7, 8]);
        // Two bytes left, which this would overrun: nothing of it goes in, nor anything after.
        ram.output(&[9, 10, 11]);
        ram.output(&[12]);
        assert!(ram.is_full());
        assert_eq!(ram.contents(), &[1, 2, 3, 4, 5, 6, 7, 8]);
        ram.clear();
        assert!(!ram.is_full());
        ram.output(&[0; 10]);
        assert_eq!(ram.contents().len(), 10);
        assert!(!ram.is_full());
    }
}
