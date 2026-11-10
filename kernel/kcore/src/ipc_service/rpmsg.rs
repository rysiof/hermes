//! RPMsg over two virtio rings in shared memory, as Zephyr's `ipc_rpmsg_static_vrings` backend lays them out and
//! OpenAMP drives them: written from the virtio 1.x specification's split virtqueues and OpenAMP's RPMsg headers and
//! name service, not by linking OpenAMP. See docs/DESIGN.md §7.65.
//!
//! The region starts with a status byte, in a word of its own, which the host sets to DRIVER_OK once the rings are
//! ready, then the buffers, `2 × num` of `buffer_size` bytes, then vring 1, then vring 0. The host is virtio's
//! driver: it owns every buffer, receives on vring 0, filling its available ring with the first `num` buffers and
//! putting each back once it's read, and sends on vring 1, a buffer of the next `num` at a time, taken back from the
//! used ring. The remote is the device: it receives what's available on vring 1 and gives it back as used, and
//! sends in what the host has made available on vring 0.
//!
//! Each message is a buffer starting with RPMsg's header: source and destination addresses, a reserved word, the
//! payload's length and flags. A remote's endpoint is announced to address 53, the name service, with its name and
//! address; the host binds an endpoint of the same name to it and says so with an empty message, which the remote
//! answers with one of its own, and from then each knows the other's address.
//!
//! What the other machine wrote is checked before it's used: a descriptor's index and its buffer, which must be one
//! of the pool's, a ring's index, which can't move on by more than the ring holds, and a header's length.

use crate::regs::Regs;
use core::sync::atomic::{Ordering, fence};

/// virtio's status bits, of which only this is used.
pub const STATUS_DRIVER_OK: u32 = 0x04;
/// Where the name service listens.
pub const NS_ADDR: u32 = 53;
/// Addresses below this are reserved, as OpenAMP has them; endpoints are given addresses from here.
pub const RESERVED_ADDRESSES: u32 = 1024;
pub const ADDR_ANY: u32 = 0xffff_ffff;
pub const HEADER_SIZE: usize = 16;
pub const NAME_SIZE: usize = 32;
/// The name service's message: a name, an address and flags.
pub const NS_MESSAGE_SIZE: usize = NAME_SIZE + 8;
pub const NS_CREATE: u32 = 0;
pub const NS_DESTROY: u32 = 1;
/// A descriptor's flag for a buffer the device writes.
pub const DESC_F_WRITE: u32 = 2;
const DESC_SIZE: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Host,
    Remote,
}

impl Role {
    pub const fn from_name(name: &str) -> Self {
        match name.as_bytes() {
            b"host" => Self::Host,
            _ => Self::Remote,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RpmsgError {
    /// The region's too small for even one descriptor's worth.
    NoMemory,
    /// The host hasn't said its rings are ready.
    NotReady,
    /// No buffer to send in, for now.
    NoBuffer,
    /// Longer than a buffer holds.
    TooLong,
    /// The endpoint isn't bound to one at the other end yet.
    NotBound,
    NoEndpoint,
    /// A name that's empty or too long.
    BadName,
    /// The other machine wrote something that can't be.
    Corrupt,
}

impl RpmsgError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::NoMemory | Self::NoBuffer => -12,
            Self::NotReady | Self::NotBound => -16,
            Self::TooLong => -90, // EMSGSIZE
            Self::NoEndpoint => -2,
            Self::BadName => -22,
            Self::Corrupt => -71, // EPROTO
        }
    }
}

const fn round_up(value: usize, align: usize) -> usize {
    value.div_ceil(align) * align
}

/// A split virtqueue's size in bytes, with its used ring at `align`: the descriptors, the available ring with
/// its event word, then the used ring with its.
pub const fn vring_size(num: usize, align: usize) -> usize {
    round_up(DESC_SIZE * num + 2 * (3 + num), align) + 2 * 3 + 8 * num
}

/// Where everything is in the region, as Zephyr's `vr_shm_configure` places it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    pub status: usize,
    pub buffers: usize,
    /// vring 0, which the host receives on.
    pub vring0: usize,
    /// vring 1, which the host sends on.
    pub vring1: usize,
    pub num: usize,
    pub buffer_size: usize,
    pub align: usize,
}

impl Layout {
    /// For a region of `size` bytes at offset `at`, as many descriptors as fit, a power of two.
    pub fn new(at: usize, size: usize, buffer_size: usize, align: usize) -> Result<Self, RpmsgError> {
        let status_size = align;
        let ring_buffers = |num: usize| round_up(buffer_size * num, align);
        let total = |num: usize| 2 * (ring_buffers(num) + round_up(vring_size(num, align), align));
        let available = size.checked_sub(status_size).ok_or(RpmsgError::NoMemory)?;
        let mut log2 = 0;
        while log2 <= 15 && available >= total(1 << log2) {
            log2 += 1;
        }
        if log2 == 0 || buffer_size < HEADER_SIZE + 1 || !align.is_power_of_two() || align < 4 {
            return Err(RpmsgError::NoMemory);
        }
        let num = 1 << (log2 - 1);
        let buffers = round_up(at + status_size, align);
        let vring1 = buffers + 2 * ring_buffers(num);
        let vring0 = round_up(vring1 + vring_size(num, align), align);
        Ok(Self {
            status: at,
            buffers,
            vring0,
            vring1,
            num,
            buffer_size,
            align,
        })
    }

    fn used(&self, ring: usize) -> usize {
        ring + round_up(DESC_SIZE * self.num + 2 * (3 + self.num), self.align)
    }

    fn avail(&self, ring: usize) -> usize {
        ring + DESC_SIZE * self.num
    }
}

/// A 16-bit field, in the word it shares.
fn read16(mem: &mut impl Regs, at: usize) -> u16 {
    let word = mem.read(at & !3).to_le_bytes();
    let i = at & 3;
    u16::from_le_bytes([word[i], word[i + 1]])
}

fn write16(mem: &mut impl Regs, at: usize, value: u16) {
    let mut word = mem.read(at & !3).to_le_bytes();
    let i = at & 3;
    word[i..i + 2].copy_from_slice(&value.to_le_bytes());
    mem.write(at & !3, u32::from_le_bytes(word));
}

/// An RPMsg header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub src: u32,
    pub dst: u32,
    pub len: u16,
    pub flags: u16,
}

impl Header {
    pub fn to_bytes(self) -> [u8; HEADER_SIZE] {
        let mut out = [0u8; HEADER_SIZE];
        out[0..4].copy_from_slice(&self.src.to_le_bytes());
        out[4..8].copy_from_slice(&self.dst.to_le_bytes());
        out[12..14].copy_from_slice(&self.len.to_le_bytes());
        out[14..16].copy_from_slice(&self.flags.to_le_bytes());
        out
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.get(..HEADER_SIZE)?;
        let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        Some(Self {
            src: word(0),
            dst: word(4),
            len: u16::from_le_bytes([bytes[12], bytes[13]]),
            flags: u16::from_le_bytes([bytes[14], bytes[15]]),
        })
    }
}

/// The name service's announcement of an endpoint.
pub fn ns_message(name: &str, addr: u32, flags: u32) -> [u8; NS_MESSAGE_SIZE] {
    let mut out = [0u8; NS_MESSAGE_SIZE];
    let bytes = name.as_bytes();
    let len = bytes.len().min(NAME_SIZE - 1);
    out[..len].copy_from_slice(&bytes[..len]);
    out[NAME_SIZE..NAME_SIZE + 4].copy_from_slice(&addr.to_le_bytes());
    out[NAME_SIZE + 4..].copy_from_slice(&flags.to_le_bytes());
    out
}

/// A name service message: the name, up to its first NUL, the address and the flags.
pub fn parse_ns(payload: &[u8]) -> Option<(&[u8], u32, u32)> {
    if payload.len() < NS_MESSAGE_SIZE {
        return None;
    }
    let name = &payload[..NAME_SIZE];
    let end = name.iter().position(|&b| b == 0).unwrap_or(NAME_SIZE);
    let word = |i: usize| u32::from_le_bytes([payload[i], payload[i + 1], payload[i + 2], payload[i + 3]]);
    Some((&name[..end], word(NAME_SIZE), word(NAME_SIZE + 4)))
}

#[derive(Clone, Copy, Debug)]
struct Endpoint {
    name: [u8; NAME_SIZE],
    name_len: usize,
    /// Registered here, not just a name the other end announced.
    registered: bool,
    local: u32,
    dest: u32,
    bound: bool,
}

impl Endpoint {
    const EMPTY: Self = Self {
        name: [0; NAME_SIZE],
        name_len: 0,
        registered: false,
        local: 0,
        dest: ADDR_ANY,
        bound: false,
    };

    fn name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    fn in_use(&self) -> bool {
        self.name_len > 0
    }
}

/// What came of looking at the rings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// The endpoint's bound to one of the other end's.
    Bound(usize),
    /// A message for the endpoint, of this length, in the buffer that was given.
    Received(usize, usize),
}

/// What [`Rpmsg::step`] came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Nothing had come.
    Idle,
    /// Something came: what it was for an endpoint, if anything, and whether the other end is to be signalled.
    Took { event: Option<Event>, notify: bool },
}

/// One end of an instance, with up to `E` endpoints.
pub struct Rpmsg<const E: usize> {
    role: Role,
    layout: Layout,
    /// What a buffer's address is called in a descriptor: where the region is as both ends agree to say it.
    device_base: u64,
    region_base: usize,
    ready: bool,
    /// Where each ring's been read up to: the host reads used rings, the remote available ones.
    last_rx: u16,
    last_tx: u16,
    /// The host's: the next of its send buffers never used, and which descriptors of vring 1 are free.
    tx_free: u64,
    endpoints: [Endpoint; E],
}

impl<const E: usize> Rpmsg<E> {
    /// `region_base` is the region's offset in the memory the rings are read through, and `device_base` its
    /// address in descriptors.
    pub const fn new(role: Role, layout: Layout, region_base: usize, device_base: u64) -> Self {
        Self {
            role,
            layout,
            device_base,
            region_base,
            ready: false,
            last_rx: 0,
            last_tx: 0,
            tx_free: 0,
            endpoints: [Endpoint::EMPTY; E],
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// The most a message can carry.
    pub fn mtu(&self) -> usize {
        self.layout.buffer_size - HEADER_SIZE
    }

    fn buffer(&self, index: usize) -> usize {
        self.layout.buffers + index * self.layout.buffer_size
    }

    /// The offset of the buffer a descriptor's address names, if it's one of the pool's, whole.
    fn buffer_at(&self, address: u64, len: usize) -> Option<usize> {
        let first = self.device_base + (self.layout.buffers - self.region_base) as u64;
        let offset = usize::try_from(address.checked_sub(first)?).ok()?;
        let size = self.layout.buffer_size;
        if offset % size != 0 || offset / size >= 2 * self.layout.num || len > size {
            return None;
        }
        Some(self.layout.buffers + offset)
    }

    fn device_address(&self, offset: usize) -> u64 {
        self.device_base + (offset - self.region_base) as u64
    }

    fn write_desc(&self, mem: &mut impl Regs, ring: usize, index: usize, buffer: usize, len: usize, flags: u32) {
        let at = ring + DESC_SIZE * index;
        let address = self.device_address(buffer);
        mem.write(at, address as u32);
        mem.write(at + 4, (address >> 32) as u32);
        mem.write(at + 8, len as u32);
        mem.write(at + 12, flags);
    }

    /// A descriptor's buffer and length, checked.
    fn read_desc(&self, mem: &mut impl Regs, ring: usize, index: usize) -> Result<(usize, usize), RpmsgError> {
        if index >= self.layout.num {
            return Err(RpmsgError::Corrupt);
        }
        let at = ring + DESC_SIZE * index;
        let address = u64::from(mem.read(at)) | u64::from(mem.read(at + 4)) << 32;
        let len = mem.read(at + 8) as usize;
        let buffer = self.buffer_at(address, len).ok_or(RpmsgError::Corrupt)?;
        Ok((buffer, len))
    }

    fn copy_out(mem: &mut impl Regs, at: usize, out: &mut [u8]) {
        for (i, chunk) in out.chunks_mut(4).enumerate() {
            let word = mem.read(at + 4 * i).to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }

    fn copy_in(mem: &mut impl Regs, at: usize, bytes: &[u8]) {
        for (i, chunk) in bytes.chunks(4).enumerate() {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            mem.write(at + 4 * i, u32::from_le_bytes(word));
        }
    }

    /// Starts it. The host sets up both rings and says so; the remote waits until it has, which this says by
    /// `NotReady`, to be tried again.
    pub fn start(&mut self, mem: &mut impl Regs) -> Result<(), RpmsgError> {
        let layout = self.layout;
        match self.role {
            Role::Host => {
                mem.write(layout.status, 0);
                for ring in [layout.vring0, layout.vring1] {
                    for word in (ring..ring + vring_size(layout.num, layout.align)).step_by(4) {
                        mem.write(word, 0);
                    }
                }
                // Every receive buffer's available to the remote to send in.
                for index in 0..layout.num {
                    self.write_desc(
                        mem,
                        layout.vring0,
                        index,
                        self.buffer(index),
                        layout.buffer_size,
                        DESC_F_WRITE,
                    );
                    write16(mem, layout.avail(layout.vring0) + 4 + 2 * index, index as u16);
                }
                fence(Ordering::SeqCst);
                write16(mem, layout.avail(layout.vring0) + 2, layout.num as u16);
                self.tx_free = if layout.num >= 64 {
                    u64::MAX
                } else {
                    (1 << layout.num) - 1
                };
                for index in 0..layout.num {
                    let buffer = self.buffer(layout.num + index);
                    self.write_desc(mem, layout.vring1, index, buffer, layout.buffer_size, 0);
                }
                fence(Ordering::SeqCst);
                mem.write(layout.status, STATUS_DRIVER_OK);
                fence(Ordering::SeqCst);
            }
            Role::Remote => {
                fence(Ordering::SeqCst);
                if mem.read(layout.status) & STATUS_DRIVER_OK == 0 {
                    return Err(RpmsgError::NotReady);
                }
            }
        }
        self.last_rx = 0;
        self.last_tx = 0;
        self.ready = true;
        Ok(())
    }

    /// Registers an endpoint, and says whether the other end is to be signalled. A remote's is announced; a host's
    /// binds to the remote's of the same name, now or once it's announced.
    pub fn register(&mut self, mem: &mut impl Regs, name: &str) -> Result<(usize, bool), RpmsgError> {
        if !self.ready {
            return Err(RpmsgError::NotReady);
        }
        let bytes = name.as_bytes();
        if bytes.is_empty() || bytes.len() >= NAME_SIZE {
            return Err(RpmsgError::BadName);
        }
        let slot = self
            .endpoints
            .iter()
            .position(|e| e.in_use() && !e.registered && e.name() == bytes)
            .or_else(|| self.endpoints.iter().position(|e| !e.in_use()))
            .ok_or(RpmsgError::NoEndpoint)?;
        let endpoint = &mut self.endpoints[slot];
        let announced = endpoint.in_use();
        endpoint.name[..bytes.len()].copy_from_slice(bytes);
        endpoint.name_len = bytes.len();
        endpoint.registered = true;
        endpoint.local = RESERVED_ADDRESSES + slot as u32;
        endpoint.bound = false;
        if !announced {
            endpoint.dest = ADDR_ANY;
        }
        match self.role {
            Role::Remote => {
                let message = ns_message(name, RESERVED_ADDRESSES + slot as u32, NS_CREATE);
                self.send_raw(mem, RESERVED_ADDRESSES + slot as u32, NS_ADDR, &message)?;
                Ok((slot, true))
            }
            Role::Host if announced => Ok((slot, self.advertise(mem, slot)?)),
            Role::Host => Ok((slot, false)),
        }
    }

    /// The host's endpoint is bound to the remote's announced address, and says so with an empty message.
    fn advertise(&mut self, mem: &mut impl Regs, slot: usize) -> Result<bool, RpmsgError> {
        self.endpoints[slot].bound = true;
        let (local, dest) = (self.endpoints[slot].local, self.endpoints[slot].dest);
        self.send_raw(mem, local, dest, &[])?;
        Ok(true)
    }

    pub fn is_bound(&self, slot: usize) -> bool {
        self.endpoints.get(slot).is_some_and(|e| e.registered && e.bound)
    }

    /// Sends on an endpoint: then the other end is to be signalled.
    pub fn send(&mut self, mem: &mut impl Regs, slot: usize, payload: &[u8]) -> Result<usize, RpmsgError> {
        let endpoint = *self
            .endpoints
            .get(slot)
            .filter(|e| e.registered)
            .ok_or(RpmsgError::NoEndpoint)?;
        if !endpoint.bound || endpoint.dest == ADDR_ANY {
            return Err(RpmsgError::NotBound);
        }
        self.send_raw(mem, endpoint.local, endpoint.dest, payload)?;
        Ok(payload.len())
    }

    /// The ring this end sends on, and the one it receives on.
    fn rings(&self) -> (usize, usize) {
        match self.role {
            Role::Host => (self.layout.vring1, self.layout.vring0),
            Role::Remote => (self.layout.vring0, self.layout.vring1),
        }
    }

    fn send_raw(&mut self, mem: &mut impl Regs, src: u32, dst: u32, payload: &[u8]) -> Result<(), RpmsgError> {
        if !self.ready {
            return Err(RpmsgError::NotReady);
        }
        if payload.len() > self.mtu() {
            return Err(RpmsgError::TooLong);
        }
        let header = Header {
            src,
            dst,
            len: payload.len() as u16,
            flags: 0,
        };
        let layout = self.layout;
        let (ring, _) = self.rings();
        let total = HEADER_SIZE + payload.len();
        match self.role {
            Role::Host => {
                self.reclaim(mem)?;
                if self.tx_free == 0 {
                    return Err(RpmsgError::NoBuffer);
                }
                let index = self.tx_free.trailing_zeros() as usize;
                let buffer = self.buffer(layout.num + index);
                Self::copy_in(mem, buffer, &header.to_bytes());
                Self::copy_in(mem, buffer + HEADER_SIZE, payload);
                self.write_desc(mem, ring, index, buffer, total, 0);
                let avail = layout.avail(ring);
                let idx = read16(mem, avail + 2);
                write16(mem, avail + 4 + 2 * (usize::from(idx) % layout.num), index as u16);
                fence(Ordering::SeqCst);
                write16(mem, avail + 2, idx.wrapping_add(1));
                fence(Ordering::SeqCst);
                self.tx_free &= !(1 << index);
            }
            Role::Remote => {
                // A buffer the host made available on the ring this end sends on.
                let avail = layout.avail(ring);
                let idx = read16(mem, avail + 2);
                let waiting = idx.wrapping_sub(self.last_tx);
                if usize::from(waiting) > layout.num {
                    return Err(RpmsgError::Corrupt);
                }
                if waiting == 0 {
                    return Err(RpmsgError::NoBuffer);
                }
                let index = usize::from(read16(mem, avail + 4 + 2 * (usize::from(self.last_tx) % layout.num)));
                let (buffer, len) = self.read_desc(mem, ring, index)?;
                if total > len {
                    return Err(RpmsgError::TooLong);
                }
                Self::copy_in(mem, buffer, &header.to_bytes());
                Self::copy_in(mem, buffer + HEADER_SIZE, payload);
                self.last_tx = self.last_tx.wrapping_add(1);
                self.put_used(mem, ring, index, total);
            }
        }
        Ok(())
    }

    /// The device's: a buffer back to the driver as used, with how much is in it.
    fn put_used(&self, mem: &mut impl Regs, ring: usize, index: usize, len: usize) {
        let used = self.layout.used(ring);
        let idx = read16(mem, used + 2);
        let element = used + 4 + 8 * (usize::from(idx) % self.layout.num);
        mem.write(element, index as u32);
        mem.write(element + 4, len as u32);
        fence(Ordering::SeqCst);
        write16(mem, used + 2, idx.wrapping_add(1));
        fence(Ordering::SeqCst);
    }

    /// The host's: buffers the remote has used on vring 1, free to send in again.
    fn reclaim(&mut self, mem: &mut impl Regs) -> Result<(), RpmsgError> {
        let layout = self.layout;
        let used = layout.used(layout.vring1);
        let idx = read16(mem, used + 2);
        if usize::from(idx.wrapping_sub(self.last_tx)) > layout.num {
            return Err(RpmsgError::Corrupt);
        }
        while self.last_tx != idx {
            let element = used + 4 + 8 * (usize::from(self.last_tx) % layout.num);
            let index = mem.read(element) as usize;
            if index >= layout.num {
                return Err(RpmsgError::Corrupt);
            }
            self.tx_free |= 1 << index;
            self.last_tx = self.last_tx.wrapping_add(1);
        }
        Ok(())
    }

    /// Takes the next message that's come, into `buffer`: its header, and its payload's length there. The buffer
    /// it came in is given back.
    fn next(&mut self, mem: &mut impl Regs, buffer: &mut [u8]) -> Result<Option<(Header, usize)>, RpmsgError> {
        let layout = self.layout;
        let (_, ring) = self.rings();
        fence(Ordering::SeqCst);
        let (index, len) = match self.role {
            Role::Host => {
                let used = layout.used(ring);
                let idx = read16(mem, used + 2);
                if usize::from(idx.wrapping_sub(self.last_rx)) > layout.num {
                    return Err(RpmsgError::Corrupt);
                }
                if idx == self.last_rx {
                    return Ok(None);
                }
                let element = used + 4 + 8 * (usize::from(self.last_rx) % layout.num);
                (mem.read(element) as usize, mem.read(element + 4) as usize)
            }
            Role::Remote => {
                let avail = layout.avail(ring);
                let idx = read16(mem, avail + 2);
                if usize::from(idx.wrapping_sub(self.last_rx)) > layout.num {
                    return Err(RpmsgError::Corrupt);
                }
                if idx == self.last_rx {
                    return Ok(None);
                }
                let index = read16(mem, avail + 4 + 2 * (usize::from(self.last_rx) % layout.num));
                (usize::from(index), 0)
            }
        };
        let (at, desc_len) = self.read_desc(mem, ring, index)?;
        let len = if self.role == Role::Host { len } else { desc_len };
        self.last_rx = self.last_rx.wrapping_add(1);
        let mut head = [0u8; HEADER_SIZE];
        Self::copy_out(mem, at, &mut head);
        let header = Header::parse(&head).ok_or(RpmsgError::Corrupt)?;
        let payload = usize::from(header.len);
        let result = if HEADER_SIZE + payload > len.min(layout.buffer_size) || payload > buffer.len() {
            Err(RpmsgError::Corrupt)
        } else {
            Self::copy_out(mem, at + HEADER_SIZE, &mut buffer[..payload]);
            Ok(Some((header, payload)))
        };
        // The buffer goes back, whatever was in it.
        match self.role {
            Role::Host => {
                let avail = layout.avail(ring);
                let idx = read16(mem, avail + 2);
                write16(mem, avail + 4 + 2 * (usize::from(idx) % layout.num), index as u16);
                fence(Ordering::SeqCst);
                write16(mem, avail + 2, idx.wrapping_add(1));
            }
            Role::Remote => self.put_used(mem, ring, index, desc_len),
        }
        result
    }

    /// Takes the next thing that's come, if anything has: what it was for an endpoint, if anything, with a
    /// message's payload in `buffer`, and whether the other end is to be signalled. One at a time, so that whoever
    /// calls can let go of this before the endpoint's told, and the endpoint can send.
    pub fn step(&mut self, mem: &mut impl Regs, buffer: &mut [u8]) -> Result<Step, RpmsgError> {
        if !self.ready {
            self.start(mem)?;
        }
        let Some((header, len)) = self.next(mem, buffer)? else {
            return Ok(Step::Idle);
        };
        // Each buffer taken goes back, which the other end may be waiting for.
        let notify = true;
        if header.dst == NS_ADDR {
            let mut event = None;
            if self.role == Role::Host
                && let Some((name, addr, flags)) = parse_ns(&buffer[..len])
                && flags == NS_CREATE
            {
                event = self.announced(mem, name, addr)?;
            }
            return Ok(Step::Took { event, notify });
        }
        let Some(slot) = self
            .endpoints
            .iter()
            .position(|e| e.registered && e.local == header.dst)
        else {
            return Ok(Step::Took { event: None, notify });
        };
        let endpoint = &mut self.endpoints[slot];
        if endpoint.dest == ADDR_ANY {
            endpoint.dest = header.src;
        }
        if len == 0 {
            if endpoint.bound {
                return Ok(Step::Took { event: None, notify });
            }
            endpoint.bound = true;
            let (local, dest) = (endpoint.local, endpoint.dest);
            self.send_raw(mem, local, dest, &[])?;
            return Ok(Step::Took {
                event: Some(Event::Bound(slot)),
                notify,
            });
        }
        Ok(Step::Took {
            event: Some(Event::Received(slot, len)),
            notify,
        })
    }

    /// Takes everything that's come, after a signal: each event to `on_event`, with a message's payload. Says
    /// whether the other end is to be signalled.
    pub fn process(
        &mut self,
        mem: &mut impl Regs,
        buffer: &mut [u8],
        mut on_event: impl FnMut(Event, &[u8]),
    ) -> Result<bool, RpmsgError> {
        let mut notify = false;
        while let Step::Took { event, notify: more } = self.step(mem, buffer)? {
            notify |= more;
            match event {
                Some(Event::Received(slot, len)) => on_event(Event::Received(slot, len), &buffer[..len]),
                Some(event) => on_event(event, &[]),
                None => {}
            }
        }
        Ok(notify)
    }

    /// The host's, for the name service's announcement of one of the remote's endpoints.
    fn announced(&mut self, mem: &mut impl Regs, name: &[u8], addr: u32) -> Result<Option<Event>, RpmsgError> {
        if name.is_empty() {
            return Ok(None);
        }
        if let Some(slot) = self.endpoints.iter().position(|e| e.in_use() && e.name() == name) {
            self.endpoints[slot].dest = addr;
            if self.endpoints[slot].registered {
                self.advertise(mem, slot)?;
                return Ok(Some(Event::Bound(slot)));
            }
            return Ok(None);
        }
        // Remembered until an endpoint of that name is registered here.
        if let Some(slot) = self.endpoints.iter().position(|e| !e.in_use()) {
            let endpoint = &mut self.endpoints[slot];
            endpoint.name[..name.len()].copy_from_slice(name);
            endpoint.name_len = name.len();
            endpoint.registered = false;
            endpoint.dest = addr;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::super::pbuf::tests::Shared;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const REGION: usize = 0x2000;
    const BUFFER: usize = 128;

    fn ends(region_base: usize, device_base: u64) -> (Shared, Rpmsg<2>, Rpmsg<2>) {
        let layout = Layout::new(region_base, REGION, BUFFER, 4).unwrap();
        // As ivshmem's memory starts: zeroed, so the status says nothing yet.
        let mem = Shared(vec![0; (region_base + REGION) / 4]);
        (
            mem,
            Rpmsg::new(Role::Host, layout, region_base, device_base),
            Rpmsg::new(Role::Remote, layout, region_base, device_base),
        )
    }

    /// Each end looks at its rings until neither has anything: every event each saw, with its payload.
    /// Every event an end saw, with its payload.
    type Seen = Vec<(Event, Vec<u8>)>;

    fn settle(mem: &mut Shared, host: &mut Rpmsg<2>, remote: &mut Rpmsg<2>) -> (Seen, Seen) {
        let mut buffer = [0u8; BUFFER];
        let (mut seen_host, mut seen_remote) = (Vec::new(), Vec::new());
        for _ in 0..10 {
            let a = host
                .process(mem, &mut buffer, |e, p| seen_host.push((e, p.to_vec())))
                .unwrap();
            let b = remote
                .process(mem, &mut buffer, |e, p| seen_remote.push((e, p.to_vec())))
                .unwrap();
            if !a && !b {
                break;
            }
        }
        (seen_host, seen_remote)
    }

    #[test]
    fn the_layout_is_zephyrs() {
        // 4 KiB at 0x1000 with buffers of 128: 8 descriptors, as Zephyr's optimal_num_desc finds.
        let layout = Layout::new(0x1000, 0x1000, 128, 4).unwrap();
        assert_eq!(layout.num, 8);
        assert_eq!(layout.status, 0x1000);
        assert_eq!(layout.buffers, 0x1004);
        assert_eq!(layout.vring1, 0x1004 + 16 * 128);
        assert_eq!(vring_size(8, 4), 16 * 8 + 6 + 2 * 8 + 2 + 6 + 8 * 8);
        assert_eq!(layout.vring0, layout.vring1 + 224, "rounded up to the alignment");
        assert!(layout.vring0 + vring_size(8, 4) <= 0x2000);
        assert_eq!(Layout::new(0, 64, 128, 4), Err(RpmsgError::NoMemory));
    }

    #[test]
    fn a_remotes_endpoint_announced_first_binds_when_the_host_registers() {
        let (mut mem, mut host, mut remote) = ends(0, 0);
        assert_eq!(
            remote.start(&mut mem),
            Err(RpmsgError::NotReady),
            "the host hasn't started"
        );
        host.start(&mut mem).unwrap();
        remote.start(&mut mem).unwrap();
        let (r, notify) = remote.register(&mut mem, "echo").unwrap();
        assert!(notify);
        let (seen_host, _) = settle(&mut mem, &mut host, &mut remote);
        assert!(seen_host.is_empty(), "nothing's registered at the host yet");
        let (h, notify) = host.register(&mut mem, "echo").unwrap();
        assert!(notify, "it's bound already, by the announcement");
        assert!(host.is_bound(h));
        let (_, seen_remote) = settle(&mut mem, &mut host, &mut remote);
        assert_eq!(seen_remote, vec![(Event::Bound(r), vec![])]);
        assert_eq!(host.send(&mut mem, h, b"to the remote"), Ok(13));
        assert_eq!(remote.send(&mut mem, r, b"to the host"), Ok(11));
        let (seen_host, seen_remote) = settle(&mut mem, &mut host, &mut remote);
        assert_eq!(seen_host, vec![(Event::Received(h, 11), b"to the host".to_vec())]);
        assert_eq!(seen_remote, vec![(Event::Received(r, 13), b"to the remote".to_vec())]);
    }

    #[test]
    fn a_hosts_endpoint_registered_first_binds_on_the_announcement() {
        let (mut mem, mut host, mut remote) = ends(0x400, 0x8000_0000);
        host.start(&mut mem).unwrap();
        let (h, notify) = host.register(&mut mem, "ping").unwrap();
        assert!(!notify);
        assert_eq!(host.send(&mut mem, h, b"x"), Err(RpmsgError::NotBound));
        remote.start(&mut mem).unwrap();
        let (r, _) = remote.register(&mut mem, "ping").unwrap();
        let (seen_host, seen_remote) = settle(&mut mem, &mut host, &mut remote);
        assert_eq!(seen_host, vec![(Event::Bound(h), vec![])]);
        assert_eq!(seen_remote, vec![(Event::Bound(r), vec![])]);
        // Descriptors carry addresses as both ends call the region, not offsets.
        let first = u64::from(mem.0[(host.layout.vring0) / 4]);
        assert_eq!(first, 0x8000_0000 + (host.layout.buffers - 0x400) as u64);
    }

    #[test]
    fn many_messages_go_round_the_rings_and_buffers_come_back() {
        let (mut mem, mut host, mut remote) = ends(0, 0);
        host.start(&mut mem).unwrap();
        remote.start(&mut mem).unwrap();
        let (r, _) = remote.register(&mut mem, "bulk").unwrap();
        let (h, _) = host.register(&mut mem, "bulk").unwrap();
        settle(&mut mem, &mut host, &mut remote);
        let num = host.layout.num;
        for round in 0..(5 * num) {
            let message = [round as u8; 40];
            host.send(&mut mem, h, &message).unwrap();
            remote.send(&mut mem, r, &message[..round % 40 + 1]).unwrap();
            let (seen_host, seen_remote) = settle(&mut mem, &mut host, &mut remote);
            assert_eq!(seen_remote, vec![(Event::Received(r, 40), message.to_vec())]);
            assert_eq!(
                seen_host,
                vec![(Event::Received(h, round % 40 + 1), message[..round % 40 + 1].to_vec())]
            );
        }
        // Without the other end taking them, a host runs out of buffers to send in after `num`.
        for _ in 0..num {
            host.send(&mut mem, h, b"unread").unwrap();
        }
        assert_eq!(host.send(&mut mem, h, b"one more"), Err(RpmsgError::NoBuffer));
        assert_eq!(host.send(&mut mem, h, &[0; BUFFER]), Err(RpmsgError::TooLong));
    }

    #[test]
    fn a_descriptor_outside_the_pool_is_refused() {
        let (mut mem, mut host, mut remote) = ends(0, 0);
        host.start(&mut mem).unwrap();
        remote.start(&mut mem).unwrap();
        let (r, _) = remote.register(&mut mem, "x").unwrap();
        let (h, _) = host.register(&mut mem, "x").unwrap();
        settle(&mut mem, &mut host, &mut remote);
        host.send(&mut mem, h, b"hello").unwrap();
        // The host's descriptor says the buffer's in the rings, not the pool.
        let ring = host.layout.vring1;
        let avail = host.layout.avail(ring);
        let idx = read16(&mut mem, avail + 2);
        let index = usize::from(read16(
            &mut mem,
            avail + 4 + 2 * (usize::from(idx - 1) % host.layout.num),
        ));
        let at = (ring + DESC_SIZE * index) / 4;
        let address = mem.0[at];
        let mut buffer = [0u8; BUFFER];
        let mut seen = Vec::new();
        mem.0[at] = host.layout.vring0 as u32;
        assert_eq!(
            remote.process(&mut mem, &mut buffer, |_, _| {}),
            Err(RpmsgError::Corrupt)
        );
        // Nor half way into a buffer, nor longer than one.
        mem.0[at] = address + 4;
        assert_eq!(
            remote.process(&mut mem, &mut buffer, |_, _| {}),
            Err(RpmsgError::Corrupt)
        );
        mem.0[at] = address;
        let len = mem.0[at + 2];
        mem.0[at + 2] = BUFFER as u32 + 1;
        assert_eq!(
            remote.process(&mut mem, &mut buffer, |_, _| {}),
            Err(RpmsgError::Corrupt)
        );
        // As it was, it's read.
        mem.0[at + 2] = len;
        remote
            .process(&mut mem, &mut buffer, |e, p| seen.push((e, p.to_vec())))
            .unwrap();
        assert_eq!(seen, vec![(Event::Received(r, 5), b"hello".to_vec())]);
    }

    #[test]
    fn a_header_longer_than_its_buffer_and_a_ring_that_jumps_are_refused() {
        let (mut mem, mut host, mut remote) = ends(0, 0);
        host.start(&mut mem).unwrap();
        remote.start(&mut mem).unwrap();
        let (r, _) = remote.register(&mut mem, "x").unwrap();
        let (h, _) = host.register(&mut mem, "x").unwrap();
        settle(&mut mem, &mut host, &mut remote);
        let _ = h;
        remote.send(&mut mem, r, b"hi").unwrap();
        // The remote's buffer claims 200 bytes of payload in a buffer of 128.
        let used = host.layout.used(host.layout.vring0);
        let last = usize::from(host.last_rx);
        let index = mem.0[(used + 4 + 8 * (last % host.layout.num)) / 4] as usize;
        let at = host.layout.buffers + index * BUFFER;
        mem.0[(at + 12) / 4] = 200;
        let mut buffer = [0u8; 512];
        assert_eq!(host.process(&mut mem, &mut buffer, |_, _| {}), Err(RpmsgError::Corrupt));
        // A used index far ahead of what was ever available.
        write16(&mut mem, used + 2, host.last_rx.wrapping_add(100));
        assert_eq!(host.process(&mut mem, &mut buffer, |_, _| {}), Err(RpmsgError::Corrupt));
    }

    #[test]
    fn a_used_ring_that_jumps_is_refused_rather_than_read_again() {
        let (mut mem, mut host, mut remote) = ends(0, 0);
        host.start(&mut mem).unwrap();
        remote.start(&mut mem).unwrap();
        let (r, _) = remote.register(&mut mem, "x").unwrap();
        host.register(&mut mem, "x").unwrap();
        settle(&mut mem, &mut host, &mut remote);
        // Round the ring more than once, so every used element holds a message that looks real.
        for _ in 0..(2 * host.layout.num) {
            remote.send(&mut mem, r, b"old").unwrap();
            settle(&mut mem, &mut host, &mut remote);
        }
        // The remote says it's used a whole ring and one more since: those elements are old ones, not new.
        let used = host.layout.used(host.layout.vring0);
        write16(
            &mut mem,
            used + 2,
            host.last_rx.wrapping_add(host.layout.num as u16 + 1),
        );
        let mut buffer = [0u8; BUFFER];
        let mut seen = Vec::new();
        let result = host.process(&mut mem, &mut buffer, |e, p| seen.push((e, p.to_vec())));
        assert_eq!(result, Err(RpmsgError::Corrupt));
        assert!(seen.is_empty(), "{} old messages taken again", seen.len());
    }

    #[test]
    fn the_name_service_message_is_openamps() {
        let message = ns_message("rpmsg-tty", 0x401, NS_CREATE);
        assert_eq!(&message[..9], b"rpmsg-tty");
        assert!(message[9..32].iter().all(|&b| b == 0));
        assert_eq!(&message[32..36], &[1, 4, 0, 0]);
        assert_eq!(parse_ns(&message), Some((&b"rpmsg-tty"[..], 0x401, NS_CREATE)));
        let header = Header {
            src: 0x400,
            dst: 53,
            len: 40,
            flags: 0,
        };
        let bytes = header.to_bytes();
        assert_eq!(&bytes[..8], &[0, 4, 0, 0, 53, 0, 0, 0]);
        assert_eq!(&bytes[12..14], &[40, 0]);
        assert_eq!(Header::parse(&bytes), Some(header));
    }
}
