// Where the two machines of tests/ivshmem put things in their shared memory, and the patterns they write: included
// by each of them.

/// The table of the two machines' IDs, `hermes_kcore::ivshmem::peers`: the test's machine is slot 0.
pub const PEER_TABLE: usize = 0x0;
/// A word each says it's written its pattern with, and one each says it's seen the other's with.
pub const TEST_WROTE: usize = 0x100;
pub const PEER_WROTE: usize = 0x104;
pub const TEST_SAW: usize = 0x108;
pub const PEER_SAW: usize = 0x10c;
/// How many rings each has had, for the doorbell's ping-pong.
pub const PINGS: usize = 0x110;
pub const PONGS: usize = 0x114;
pub const TEST_PATTERN: usize = 0x1000;
pub const PEER_PATTERN: usize = 0x8_0000;
/// Words of each pattern: 64 KiB, across the middle of the memory and up to its end.
pub const WORDS: usize = 0x4000;
pub const DONE: u32 = 0x600d_0001;

pub fn test_word(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9e37_79b9) ^ 0x7e57_0000
}

pub fn peer_word(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x85eb_ca6b) ^ 0x0beb_0000
}

/// Waits for a word to be `value`, up to `millis`.
pub fn wait_for(ivshmem: &hermes::ivshmem::Ivshmem, offset: usize, value: u32, millis: u64) -> bool {
    let deadline = hermes::time::uptime_millis() + millis;
    while hermes::time::uptime_millis() < deadline {
        if ivshmem.read32(offset) == Some(value) {
            return true;
        }
        hermes::time::sleep(1);
    }
    false
}
