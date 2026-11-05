//! A native subset of Thread, the mesh network on 802.15.4 and 6LoWPAN: its network key and the keys that
//! come from it, the mesh-local prefix and the addresses on it, and MLE's attach of a child to a leader,
//! secured as Thread secures MLE. Zephyr has OpenThread, in C++, for all of Thread; this is not OpenThread
//! and not all of Thread. See docs/DESIGN.md §7.50.
//!
//! A [`Node`] is a leader, which forms the partition and takes children, or a child, which finds a parent
//! by Parent Request, Parent Response, Child ID Request and Child ID Response, each answering the other's
//! challenge. Both are given the same dataset, as OpenThread's `dataset` commands give nodes theirs: there's
//! no commissioning. MLE's messages go in UDP to and from port 19788 on link-local addresses, and the node
//! hands them to its link to send rather than to the IPv6 stack, as Zephyr's L2 for OpenThread does.
//!
//! What isn't here: routers other than the leader, so no mesh, no routing and no REEDs, Link Request or
//! Advertisement; MAC frame security, which Thread puts on every data frame and this sends without; key
//! rotation; child supervision, Child Update and timeouts; sleepy children and their parents' queues;
//! network data beyond the mesh-local prefix's context; commissioning, MeshCoP and DTLS; SRP, DNS and border
//! routers.

pub mod mle;

#[cfg(test)]
mod tests;

use core::net::Ipv6Addr;
use mle::{Message, MleError, command, tlv};

/// HMAC-SHA256 and AES-128-CCM with a 4-byte MIC, which the kernel takes from `hermes_crypto`.
pub trait Crypto {
    fn hmac_sha256(&self, key: &[u8], data: &[u8]) -> [u8; 32];
    fn ccm_seal(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &mut [u8; 4]);
    /// Decrypts in place if the MIC's right, and says so.
    fn ccm_open(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &[u8; 4]) -> bool;
}

/// What a node needs to know of its network: Thread's Active Operational Dataset, the parts of it used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dataset {
    pub network_key: [u8; 16],
    pub pan_id: u16,
    pub channel: u8,
    pub mesh_local_prefix: [u8; 8],
    pub key_sequence: u32,
}

/// The keys of a key sequence: Thread's KeyGen, HMAC-SHA256 under the network key of the sequence
/// number and "Thread", the first half for MLE and the second for the MAC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Keys {
    pub mle: [u8; 16],
    pub mac: [u8; 16],
}

pub fn keys(crypto: &impl Crypto, network_key: &[u8; 16], sequence: u32) -> Keys {
    let mut data = [0; 10];
    data[..4].copy_from_slice(&sequence.to_be_bytes());
    data[4..].copy_from_slice(b"Thread");
    let hash = crypto.hmac_sha256(network_key, &data);
    let (mut mle, mut mac) = ([0; 16], [0; 16]);
    mle.copy_from_slice(&hash[..16]);
    mac.copy_from_slice(&hash[16..]);
    Keys { mle, mac }
}

/// An address on a /64 with a 64-bit interface identifier.
pub fn address(prefix: [u8; 8], iid: [u8; 8]) -> Ipv6Addr {
    let mut o = [0; 16];
    o[..8].copy_from_slice(&prefix);
    o[8..].copy_from_slice(&iid);
    Ipv6Addr::from(o)
}

/// The routing locator's interface identifier: 0000:00ff:fe00:RLOC16.
pub fn rloc_iid(rloc16: u16) -> [u8; 8] {
    let [high, low] = rloc16.to_be_bytes();
    [0, 0, 0, 0xff, 0xfe, 0, high, low]
}

/// The link-local address of an extended address, as an EUI-64 reads.
pub fn link_local(ext: [u8; 8]) -> Ipv6Addr {
    let mut iid = ext;
    iid[0] ^= 0x02;
    address([0xfe, 0x80, 0, 0, 0, 0, 0, 0], iid)
}

/// Link-local all-routers, where a Parent Request goes.
pub const ALL_ROUTERS: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 2);

/// MLE's version TLV: Thread 1.1.
const VERSION: u16 = 2;
/// A minimal end device that's always listening and wants all the network data: R and N.
const MODE_CHILD: u8 = 0x09;
/// The Scan Mask TLV's bit for routers.
const SCAN_ROUTERS: u8 = 0x80;
/// How long a child asks to be kept, in seconds.
const CHILD_TIMEOUT: u32 = 240;
/// How long a child waits for a Parent Response, or a Child ID Response, before it asks again.
pub const RETRY_MS: u64 = 1000;
const ROUTER_ID_SHIFT: u16 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Disabled,
    /// A child with no parent yet.
    Detached,
    Child,
    Leader,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Attach {
    /// Waiting for a Parent Response to this challenge.
    Parent,
    /// Waiting for a Child ID Response from this parent.
    ChildId,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Parent {
    ext: [u8; 8],
    rloc16: u16,
    last_counter: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Child {
    ext: [u8; 8],
    /// Its RLOC16 once it has one: until then it's only answered a Parent Request.
    rloc16: Option<u16>,
    challenge: [u8; 8],
    last_counter: u32,
}

/// Something that's happened that the link should know of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    None,
    /// This node is a child now, with this RLOC16, and its parent is this.
    Attached {
        rloc16: u16,
        parent: u16,
    },
    /// A child's attached to this leader.
    ChildAdded {
        rloc16: u16,
        ext: [u8; 8],
    },
    /// A message was refused, and why.
    Refused(MleError),
}

/// Messages are written into this much room, which is more than any here needs.
pub const MESSAGE_ROOM: usize = 160;

/// A Thread node, leader or child, with up to `CHILDREN` children if it's a leader.
pub struct Node<const CHILDREN: usize> {
    pub dataset: Dataset,
    keys: Keys,
    /// The extended address, as an EUI-64 reads.
    pub ext: [u8; 8],
    role: Role,
    rloc16: u16,
    counter: u32,
    // A child's.
    attach: Attach,
    challenge: [u8; 8],
    parent: Option<Parent>,
    candidate: Option<(Parent, [u8; 8])>,
    retry_at: u64,
    pub parent_requests: u32,
    // A leader's.
    partition_id: u32,
    children: [Option<Child>; CHILDREN],
}

fn random8(rng: &mut impl FnMut() -> u32) -> [u8; 8] {
    let mut out = [0; 8];
    out[..4].copy_from_slice(&rng().to_be_bytes());
    out[4..].copy_from_slice(&rng().to_be_bytes());
    out
}

impl<const CHILDREN: usize> Node<CHILDREN> {
    pub fn new(crypto: &impl Crypto, dataset: Dataset, ext: [u8; 8]) -> Self {
        Node {
            keys: keys(crypto, &dataset.network_key, dataset.key_sequence),
            dataset,
            ext,
            role: Role::Disabled,
            rloc16: 0xfffe,
            counter: 0,
            attach: Attach::Parent,
            challenge: [0; 8],
            parent: None,
            candidate: None,
            retry_at: 0,
            parent_requests: 0,
            partition_id: 0,
            children: [None; CHILDREN],
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn rloc16(&self) -> u16 {
        self.rloc16
    }

    pub fn keys(&self) -> Keys {
        self.keys
    }

    pub fn link_local(&self) -> Ipv6Addr {
        link_local(self.ext)
    }

    /// The routing locator, on the mesh-local prefix.
    pub fn rloc(&self) -> Ipv6Addr {
        address(self.dataset.mesh_local_prefix, rloc_iid(self.rloc16))
    }

    pub fn children(&self) -> impl Iterator<Item = u16> + '_ {
        self.children.iter().flatten().filter_map(|c| c.rloc16)
    }

    /// Forms a partition and leads it, with a router ID of `rng`'s choosing.
    pub fn start_leader(&mut self, rng: &mut impl FnMut() -> u32) {
        self.role = Role::Leader;
        self.partition_id = rng();
        let router_id = (rng() % 63) as u16;
        self.rloc16 = router_id << ROUTER_ID_SHIFT;
        self.children = [None; CHILDREN];
    }

    /// Starts looking for a parent, at once.
    pub fn start_child(&mut self, now: u64) {
        self.role = Role::Detached;
        self.rloc16 = 0xfffe;
        self.parent = None;
        self.candidate = None;
        self.attach = Attach::Parent;
        self.retry_at = now;
    }

    /// When [`Node::poll`] next has something to do.
    pub fn next_deadline(&self) -> Option<u64> {
        (self.role == Role::Detached).then_some(self.retry_at)
    }

    fn send(
        &mut self,
        crypto: &impl Crypto,
        dst: Ipv6Addr,
        command: u8,
        build: impl FnOnce(&mut mle::Tlvs<'_>) -> Result<(), MleError>,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) {
        let mut buffer = [0; MESSAGE_ROOM];
        let plain_len = {
            let Ok(mut tlvs) = mle::Tlvs::new(&mut buffer[mle::SECURE_HEADER..MESSAGE_ROOM - mle::MIC_LEN], command)
            else {
                return;
            };
            if build(&mut tlvs).is_err() {
                return;
            }
            tlvs.len()
        };
        let counter = self.counter;
        self.counter = self.counter.wrapping_add(1);
        let src = self.link_local();
        if let Ok(length) = mle::seal(
            crypto,
            &self.keys.mle,
            self.dataset.key_sequence,
            counter,
            src,
            dst,
            &mut buffer,
            plain_len,
        ) {
            out(dst, &buffer[..length]);
        }
    }

    fn leader_data(&self) -> [u8; 8] {
        let mut d = [0; 8];
        d[..4].copy_from_slice(&self.partition_id.to_be_bytes());
        d[4] = 64;
        d[7] = (self.leader_rloc16() >> ROUTER_ID_SHIFT) as u8;
        d
    }

    fn leader_rloc16(&self) -> u16 {
        match self.role {
            Role::Leader => self.rloc16,
            _ => self.parent.map(|p| p.rloc16).unwrap_or(0xfffe) & !0x1ff,
        }
    }

    /// Does what's due: a detached child's Parent Request, or its Child ID Request again.
    pub fn poll(
        &mut self,
        crypto: &impl Crypto,
        now: u64,
        rng: &mut impl FnMut() -> u32,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) {
        if self.role != Role::Detached || now < self.retry_at {
            return;
        }
        self.retry_at = now + RETRY_MS;
        if let (Attach::ChildId, Some((parent, response))) = (self.attach, self.candidate) {
            self.send_child_id_request(crypto, parent, response, out);
            return;
        }
        self.attach = Attach::Parent;
        self.challenge = random8(rng);
        self.parent_requests += 1;
        let challenge = self.challenge;
        self.send(
            crypto,
            ALL_ROUTERS,
            command::PARENT_REQUEST,
            |t| {
                t.put(tlv::MODE, &[MODE_CHILD])?
                    .put(tlv::CHALLENGE, &challenge)?
                    .put(tlv::SCAN_MASK, &[SCAN_ROUTERS])?
                    .put(tlv::VERSION, &VERSION.to_be_bytes())?;
                Ok(())
            },
            out,
        );
    }

    fn send_child_id_request(
        &mut self,
        crypto: &impl Crypto,
        parent: Parent,
        response: [u8; 8],
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) {
        let counter = self.counter;
        self.send(
            crypto,
            link_local(parent.ext),
            command::CHILD_ID_REQUEST,
            |t| {
                t.put(tlv::RESPONSE, &response)?
                    .put(tlv::LINK_FRAME_COUNTER, &0u32.to_be_bytes())?
                    .put(tlv::MLE_FRAME_COUNTER, &counter.to_be_bytes())?
                    .put(tlv::MODE, &[MODE_CHILD])?
                    .put(tlv::TIMEOUT, &CHILD_TIMEOUT.to_be_bytes())?
                    .put(tlv::VERSION, &VERSION.to_be_bytes())?
                    .put(tlv::TLV_REQUEST, &[tlv::ADDRESS16, tlv::NETWORK_DATA])?;
                Ok(())
            },
            out,
        );
    }

    /// Takes an MLE message, the UDP payload from `src`, a link-local address, to `dst`. Answers it through
    /// `out` if it wants an answer.
    pub fn input(
        &mut self,
        crypto: &impl Crypto,
        src: Ipv6Addr,
        dst: Ipv6Addr,
        payload: &mut [u8],
        rng: &mut impl FnMut() -> u32,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) -> Event {
        if self.role == Role::Disabled || !src.is_unicast_link_local() {
            return Event::None;
        }
        let sender = mle::extended_of(src);
        let last = match self.role {
            Role::Leader => self
                .children
                .iter()
                .flatten()
                .find(|c| c.ext == sender)
                .map(|c| c.last_counter),
            _ => self
                .parent
                .or(self.candidate.map(|(p, _)| p))
                .filter(|p| p.ext == sender)
                .map(|p| p.last_counter),
        };
        let (secured, plain) = match mle::open(
            crypto,
            &self.keys.mle,
            self.dataset.key_sequence,
            last,
            src,
            dst,
            payload,
        ) {
            Ok(opened) => opened,
            Err(error) => return Event::Refused(error),
        };
        let Ok(message) = Message::parse(plain) else {
            return Event::Refused(MleError::Malformed);
        };
        match (self.role, message.command) {
            (Role::Leader, command::PARENT_REQUEST) => {
                self.parent_request(crypto, sender, secured.counter, &message, rng, out)
            }
            (Role::Leader, command::CHILD_ID_REQUEST) => {
                self.child_id_request(crypto, sender, secured.counter, &message, out)
            }
            (Role::Detached, command::PARENT_RESPONSE) => {
                self.parent_response(crypto, sender, secured.counter, &message, out)
            }
            (Role::Detached, command::CHILD_ID_RESPONSE) => self.child_id_response(sender, secured.counter, &message),
            _ => Event::None,
        }
    }

    fn parent_request(
        &mut self,
        crypto: &impl Crypto,
        sender: [u8; 8],
        counter: u32,
        message: &Message<'_>,
        rng: &mut impl FnMut() -> u32,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) -> Event {
        let Some(their) = message.get(tlv::CHALLENGE) else {
            return Event::Refused(MleError::Malformed);
        };
        if message
            .get(tlv::SCAN_MASK)
            .is_none_or(|m| m.first().is_none_or(|m| m & SCAN_ROUTERS == 0))
        {
            return Event::None;
        }
        let challenge = random8(rng);
        let slot = match self.children.iter().position(|c| c.is_some_and(|c| c.ext == sender)) {
            Some(index) => index,
            None => match self.children.iter().position(Option::is_none) {
                Some(index) => index,
                None => return Event::None,
            },
        };
        self.children[slot] = Some(Child {
            ext: sender,
            rloc16: None,
            challenge,
            last_counter: counter,
        });
        let mut response = [0u8; 8];
        let length = their.len().min(8);
        response[..length].copy_from_slice(&their[..length]);
        let (rloc16, leader_data, counter_out) = (self.rloc16, self.leader_data(), self.counter);
        self.send(
            crypto,
            link_local(sender),
            command::PARENT_RESPONSE,
            |t| {
                t.put(tlv::SOURCE_ADDRESS, &rloc16.to_be_bytes())?
                    .put(tlv::LEADER_DATA, &leader_data)?
                    .put(tlv::LINK_FRAME_COUNTER, &0u32.to_be_bytes())?
                    .put(tlv::MLE_FRAME_COUNTER, &counter_out.to_be_bytes())?
                    .put(tlv::RESPONSE, &response[..length])?
                    .put(tlv::CHALLENGE, &challenge)?
                    .put(tlv::LINK_MARGIN, &[40])?
                    .put(tlv::CONNECTIVITY, &[0x40, 0, 0, 1, 0, 1, 1, 0, 0, 0])?
                    .put(tlv::VERSION, &VERSION.to_be_bytes())?;
                Ok(())
            },
            out,
        );
        Event::None
    }

    fn child_id_request(
        &mut self,
        crypto: &impl Crypto,
        sender: [u8; 8],
        counter: u32,
        message: &Message<'_>,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) -> Event {
        let Some(index) = self.children.iter().position(|c| c.is_some_and(|c| c.ext == sender)) else {
            return Event::None;
        };
        let Some(child) = self.children[index].as_mut() else {
            return Event::None;
        };
        child.last_counter = counter;
        // It has to answer the challenge this leader gave it.
        if message.get(tlv::RESPONSE) != Some(&child.challenge[..]) {
            return Event::Refused(MleError::Unauthentic);
        }
        let rloc16 = self.rloc16 | (index as u16 + 1);
        child.rloc16 = Some(rloc16);
        let (source, leader_data) = (self.rloc16, self.leader_data());
        self.send(
            crypto,
            link_local(sender),
            command::CHILD_ID_RESPONSE,
            |t| {
                t.put(tlv::SOURCE_ADDRESS, &source.to_be_bytes())?
                    .put(tlv::LEADER_DATA, &leader_data)?
                    .put(tlv::ADDRESS16, &rloc16.to_be_bytes())?
                    .put(tlv::NETWORK_DATA, &[])?;
                Ok(())
            },
            out,
        );
        Event::ChildAdded { rloc16, ext: sender }
    }

    fn parent_response(
        &mut self,
        crypto: &impl Crypto,
        sender: [u8; 8],
        counter: u32,
        message: &Message<'_>,
        out: &mut impl FnMut(Ipv6Addr, &[u8]),
    ) -> Event {
        if self.attach != Attach::Parent {
            return Event::None;
        }
        // It has to answer this child's challenge, or it's an old one, or a forgery.
        if message.get(tlv::RESPONSE) != Some(&self.challenge[..]) {
            return Event::Refused(MleError::Unauthentic);
        }
        let (Some(rloc16), Some(challenge)) = (message.get_u16(tlv::SOURCE_ADDRESS), message.get(tlv::CHALLENGE))
        else {
            return Event::Refused(MleError::Malformed);
        };
        let mut response = [0; 8];
        if challenge.len() != 8 || message.get(tlv::LEADER_DATA).is_none_or(|d| d.len() != 8) {
            return Event::Refused(MleError::Malformed);
        }
        response.copy_from_slice(challenge);
        let parent = Parent {
            ext: sender,
            rloc16,
            last_counter: counter,
        };
        self.candidate = Some((parent, response));
        self.attach = Attach::ChildId;
        self.send_child_id_request(crypto, parent, response, out);
        Event::None
    }

    fn child_id_response(&mut self, sender: [u8; 8], counter: u32, message: &Message<'_>) -> Event {
        let Some((mut parent, _)) = self
            .candidate
            .filter(|(p, _)| p.ext == sender && self.attach == Attach::ChildId)
        else {
            return Event::None;
        };
        let Some(rloc16) = message.get_u16(tlv::ADDRESS16) else {
            return Event::Refused(MleError::Malformed);
        };
        // A child's RLOC16 is its parent's with a child ID.
        if rloc16 & !0x1ff != parent.rloc16 || rloc16 & 0x1ff == 0 {
            return Event::Refused(MleError::Malformed);
        }
        parent.last_counter = counter;
        self.parent = Some(parent);
        self.candidate = None;
        self.rloc16 = rloc16;
        self.role = Role::Child;
        Event::Attached {
            rloc16,
            parent: parent.rloc16,
        }
    }
}
