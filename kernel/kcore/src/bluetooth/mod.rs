//! Bluetooth Low Energy, as Zephyr's `subsys/bluetooth`: a controller and a host, with HCI between them. All of it
//! is here, with no radio in sight, so that it runs on the host against a simulated air as well as on an nRF52840
//! against another node: see docs/DESIGN.md §7.49.
//!
//! - [`pdu`]: what goes on air, the advertising channel's PDUs and the data channel's, and LL control PDUs.
//! - [`chsel`]: which data channel each connection event is on, by channel selection algorithm #1 and #2.
//! - [`ll`]: the link layer, driven by a radio's callbacks with the time passed in: advertising, scanning,
//!   initiating, and a connection in either role.
//! - [`hci`]: HCI's commands, events and ACL data, and [`controller`], which takes them and drives the link layer.
//! - [`l2cap`], [`att`], [`gatt`], [`gap`] and [`host`]: the host, over HCI.
//! - [`smp`]: LE Secure Connections pairing's functions and its protocol.
//!
//! Every packet format and procedure is from the Core Specification, version 5.3: Vol 6 Part B for the link layer,
//! Vol 4 Part E for HCI, Vol 3 Parts A, F, G and H for L2CAP, ATT, GATT and SMP, and Vol 3 Part C for GAP.

pub mod att;
pub mod ccm;
pub mod chsel;
pub mod coc;
pub mod controller;
pub mod gap;
pub mod gatt;
pub mod hci;
pub mod host;
pub mod l2cap;
pub mod ll;
pub mod mesh;
pub mod pdu;
pub mod smp;

#[cfg(test)]
mod air;

/// Microseconds on the link layer's clock, which is 32 bits and wraps, every 71 minutes. Nothing the link
/// layer schedules is more than half of that away, so two instants compare by their difference.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Instant(pub u32);

impl Instant {
    pub const fn add(self, us: u32) -> Self {
        Self(self.0.wrapping_add(us))
    }

    pub const fn sub(self, us: u32) -> Self {
        Self(self.0.wrapping_sub(us))
    }

    /// How long after `earlier` this is, negative if it's before.
    pub const fn since(self, earlier: Instant) -> i32 {
        self.0.wrapping_sub(earlier.0) as i32
    }

    pub const fn is_before(self, other: Instant) -> bool {
        self.since(other) < 0
    }
}

/// A device address, six bytes as they go on air, least significant first, and whether it's random.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Address {
    pub bytes: [u8; 6],
    pub random: bool,
}

impl Address {
    pub const fn new(bytes: [u8; 6], random: bool) -> Self {
        Self { bytes, random }
    }

    /// HCI's address type: 0 public, 1 random.
    pub const fn kind(self) -> u8 {
        self.random as u8
    }

    /// A random static address from the 48 bits a chip keeps for it, as Zephyr makes one from an nRF's
    /// FICR: its two top bits set, Vol 6 Part B 1.3.2.1.
    pub const fn random_static(low: u32, high: u16) -> Self {
        let l = low.to_le_bytes();
        let h = (high | 0xc000).to_le_bytes();
        Self::new([l[0], l[1], l[2], l[3], h[0], h[1]], true)
    }
}

impl core::fmt::Display for Address {
    /// As Zephyr prints one: most significant byte first.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let b = self.bytes;
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} ({})",
            b[5],
            b[4],
            b[3],
            b[2],
            b[1],
            b[0],
            if self.random { "random" } else { "public" }
        )
    }
}

/// A UUID as ATT has them: 16 bits for the Bluetooth SIG's, which are offsets into its base UUID, or 128.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Uuid {
    U16(u16),
    U128([u8; 16]),
}

/// 0000xxxx-0000-1000-8000-00805F9B34FB, least significant byte first as ATT sends it.
const BASE_UUID: [u8; 16] = [
    0xfb, 0x34, 0x9b, 0x5f, 0x80, 0x00, 0x00, 0x80, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

impl Uuid {
    /// From 2 or 16 bytes, least significant first.
    pub fn from_le(bytes: &[u8]) -> Option<Self> {
        match bytes.len() {
            2 => Some(Self::U16(u16::from_le_bytes([bytes[0], bytes[1]]))),
            16 => {
                let mut b = [0; 16];
                b.copy_from_slice(bytes);
                Some(Self::U128(b).shortened())
            }
            _ => None,
        }
    }

    /// The SIG's 128-bit form of a 16-bit UUID, or itself.
    pub fn to_u128(self) -> [u8; 16] {
        match self {
            Self::U16(short) => {
                let mut b = BASE_UUID;
                b[12..14].copy_from_slice(&short.to_le_bytes());
                b
            }
            Self::U128(b) => b,
        }
    }

    /// A 128-bit UUID that's one of the SIG's in its 16-bit form, so the two compare equal.
    fn shortened(self) -> Self {
        let b = self.to_u128();
        if b[..12] == BASE_UUID[..12] && b[14..] == BASE_UUID[14..] {
            Self::U16(u16::from_le_bytes([b[12], b[13]]))
        } else {
            self
        }
    }

    pub fn len(self) -> usize {
        match self {
            Self::U16(_) => 2,
            Self::U128(_) => 16,
        }
    }

    pub fn is_empty(self) -> bool {
        false
    }

    /// Writes it least significant byte first, returning how much it took.
    pub fn write_le(self, out: &mut [u8]) -> usize {
        match self {
            Self::U16(short) => out[..2].copy_from_slice(&short.to_le_bytes()),
            Self::U128(b) => out[..16].copy_from_slice(&b),
        }
        self.len()
    }
}

/// A byte buffer of a fixed capacity, for building PDUs without an allocator.
#[derive(Clone, Copy)]
pub struct Buf<const N: usize> {
    pub data: [u8; N],
    pub len: usize,
}

impl<const N: usize> Buf<N> {
    pub const fn new() -> Self {
        Self { data: [0; N], len: 0 }
    }

    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let mut b = Self::new();
        b.extend(bytes).then_some(b)
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }

    /// Appends, or returns false and leaves it as it was if there's no room.
    pub fn extend(&mut self, bytes: &[u8]) -> bool {
        if self.len + bytes.len() > N {
            return false;
        }
        self.data[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        true
    }

    pub fn push(&mut self, byte: u8) -> bool {
        self.extend(&[byte])
    }

    pub fn push_u16(&mut self, value: u16) -> bool {
        self.extend(&value.to_le_bytes())
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<const N: usize> PartialEq for Buf<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<const N: usize> Eq for Buf<N> {}

impl<const N: usize> Default for Buf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> core::fmt::Debug for Buf<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:02x?}", self.as_slice())
    }
}

/// A first-in, first-out queue of a fixed capacity.
#[derive(Clone, Copy, Debug)]
pub struct Queue<T: Copy, const N: usize> {
    items: [Option<T>; N],
    head: usize,
    len: usize,
}

impl<T: Copy, const N: usize> Queue<T, N> {
    pub const fn new() -> Self {
        Self {
            items: [None; N],
            head: 0,
            len: 0,
        }
    }

    /// Adds to the back, or gives it back if it's full.
    pub fn push(&mut self, item: T) -> Result<(), T> {
        if self.len == N {
            return Err(item);
        }
        self.items[(self.head + self.len) % N] = Some(item);
        self.len += 1;
        Ok(())
    }

    /// Adds to the front, for what has to go first.
    pub fn push_front(&mut self, item: T) -> Result<(), T> {
        if self.len == N {
            return Err(item);
        }
        self.head = (self.head + N - 1) % N;
        self.items[self.head] = Some(item);
        self.len += 1;
        Ok(())
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let item = self.items[self.head].take();
        self.head = (self.head + 1) % N;
        self.len -= 1;
        item
    }

    pub fn front(&self) -> Option<&T> {
        if self.len == 0 {
            None
        } else {
            self.items[self.head].as_ref()
        }
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        if index >= self.len {
            None
        } else {
            self.items[(self.head + index) % N].as_ref()
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_full(&self) -> bool {
        self.len == N
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

impl<T: Copy, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A small pseudo-random generator for the link layer's choices: access addresses, hops and advertising delays.
/// Seeded from the chip's RNG; nothing here is for secrets, which come from that RNG directly.
#[derive(Clone, Copy, Debug)]
pub struct Rng(u32);

impl Rng {
    pub const fn new(seed: u32) -> Self {
        Self(if seed == 0 { 0x2545_f491 } else { seed })
    }

    /// xorshift32.
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// In `0..bound`.
    pub fn below(&mut self, bound: u32) -> u32 {
        if bound == 0 { 0 } else { self.next_u32() % bound }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_compare_across_a_wrap() {
        let before = Instant(u32::MAX - 10);
        let after = before.add(20);
        assert_eq!(after.0, 9);
        assert!(before.is_before(after));
        assert_eq!(after.since(before), 20);
        assert_eq!(before.since(after), -20);
    }

    #[test]
    fn random_static_has_its_top_bits_set_and_prints_as_zephyr() {
        let a = Address::random_static(0xaabb_ccdd, 0x0000);
        assert_eq!(a.bytes, [0xdd, 0xcc, 0xbb, 0xaa, 0x00, 0xc0]);
        assert_eq!(std::format!("{}", a), "C0:00:AA:BB:CC:DD (random)");
    }

    #[test]
    fn uuids_in_both_forms_compare_equal() {
        let hrs = Uuid::U16(0x180d);
        assert_eq!(Uuid::from_le(&hrs.to_u128()), Some(hrs));
        assert_eq!(Uuid::from_le(&[0x0d, 0x18]), Some(hrs));
        let custom = [7u8; 16];
        assert_eq!(Uuid::from_le(&custom), Some(Uuid::U128(custom)));
        assert_eq!(Uuid::from_le(&[1, 2, 3]), None);
    }
}
