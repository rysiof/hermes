//! The handlers, with requests as a client sends them and the bootloader's swap between, on simulated flash.

extern crate std;

use super::*;
use crate::cbor::Item;
use crate::image::{Build, Version, signed_len};
use crate::swap::{self, Config, Slots};
use hermes_crypto::ed25519::SigningKey;
use hermes_kcore::storage::sim::SimFlash;
use std::string::String;
use std::vec;
use std::vec::Vec;

const SECTOR: usize = 4096;
type Area = SimFlash<Vec<u8>>;

fn area(sectors: usize) -> Area {
    SimFlash::new(vec![0; sectors * SECTOR], SECTOR, 4)
}

fn key() -> SigningKey {
    SigningKey::from_seed(&[5; 32])
}

fn image(version: Version, length: usize) -> Vec<u8> {
    let body: Vec<u8> = (0..length)
        .map(|i| (i * 7 + usize::from(version.major)) as u8)
        .collect();
    let build = Build {
        version,
        load_addr: 0x4000_0000,
        header_size: 32,
        security_counter: None,
        extra_flags: 0,
    };
    let mut out = vec![0; signed_len(length, &build)];
    image::sign(&mut out, &body, &build, &key()).unwrap();
    out
}

fn put(flash: &mut Area, bytes: &[u8]) {
    let mut padded = bytes.to_vec();
    padded.resize(bytes.len().next_multiple_of(4), 0xff);
    flash.write(0, &padded).unwrap();
}

struct Rig {
    pair: Pair<Area, Area>,
    server: Server,
    seq: u8,
    scratch: Option<Area>,
}

const V1: Version = Version::new(1, 0, 0, 0);
const V2: Version = Version::new(1, 1, 0, 5);

impl Rig {
    fn new() -> Self {
        let mut pair = Pair {
            primary: area(8),
            secondary: area(8),
        };
        put(&mut pair.primary, &image(V1, 5000));
        Self {
            pair,
            server: Server::new(Groups { os: true, image: true }, 2048),
            seq: 0,
            scratch: None,
        }
    }

    /// Sends a request, and gives back the answer's header and map.
    fn ask(
        &mut self,
        op: Op,
        group: u16,
        id: u8,
        body: impl FnOnce(&mut Encoder) -> Result<(), CborError>,
    ) -> (Header, Vec<u8>, Action) {
        let mut request = [0u8; 2048];
        let mut encoder = Encoder::new(&mut request[8..]);
        body(&mut encoder).unwrap();
        let length = encoder.len();
        self.seq = self.seq.wrapping_add(1);
        let header = Header {
            op,
            version: 1,
            flags: 0,
            length: length as u16,
            group,
            seq: self.seq,
            id,
        };
        request[..8].copy_from_slice(&header.to_bytes());
        let mut response = [0u8; 2048];
        let (size, action) = self
            .server
            .handle(&mut self.pair, &request[..8 + length], &mut response);
        let reply = Header::parse(&response[..size]).unwrap();
        assert_eq!(
            (reply.group, reply.id, reply.seq, reply.version),
            (group, id, self.seq, 1)
        );
        assert_eq!(reply.length as usize, size - 8);
        (reply, response[8..size].to_vec(), action)
    }

    fn rc(
        &mut self,
        op: Op,
        group: u16,
        id: u8,
        body: impl FnOnce(&mut Encoder) -> Result<(), CborError>,
    ) -> Option<u64> {
        let (_, map, _) = self.ask(op, group, id, body);
        find(&map, "rc").map(|item| match item {
            Value::Unsigned(value) => value,
            other => panic!("rc is {other:?}"),
        })
    }

    fn list(&mut self) -> Vec<SlotState> {
        let (_, map, _) = self.ask(Op::Read, smp::group::IMAGE, 0, |e| e.map(0).map(|_| ()));
        parse_list(&map)
    }

    fn upload(&mut self, image: &[u8], chunk: usize, sha: Option<[u8; 32]>) -> Option<u64> {
        let mut offset = 0;
        while offset < image.len() {
            let end = (offset + chunk).min(image.len());
            let (_, map, _) = self.ask(Op::Write, smp::group::IMAGE, 1, |e| {
                e.map(if offset == 0 { 3 + usize::from(sha.is_some()) } else { 2 })?;
                e.text("off")?
                    .unsigned(offset as u64)?
                    .text("data")?
                    .bytes(&image[offset..end])?;
                if offset == 0 {
                    e.text("len")?.unsigned(image.len() as u64)?;
                    if let Some(sha) = &sha {
                        e.text("sha")?.bytes(sha)?;
                    }
                }
                Ok(())
            });
            match (find(&map, "rc"), find(&map, "off")) {
                (Some(Value::Unsigned(0)), Some(Value::Unsigned(next))) => offset = next as usize,
                (Some(Value::Unsigned(rc)), _) => return Some(rc),
                other => panic!("{other:?}"),
            }
        }
        None
    }

    fn set(&mut self, hash: Option<[u8; 32]>, confirm: bool) -> (Option<u64>, Vec<SlotState>) {
        let (_, map, _) = self.ask(Op::Write, smp::group::IMAGE, 0, |e| {
            e.map(1 + usize::from(hash.is_some()))?.text("confirm")?.bool(confirm)?;
            if let Some(hash) = &hash {
                e.text("hash")?.bytes(hash)?;
            }
            Ok(())
        });
        match find(&map, "rc") {
            Some(Value::Unsigned(rc)) => (Some(rc), Vec::new()),
            _ => (None, parse_list(&map)),
        }
    }

    /// The bootloader's turn, with the slots and a scratch partition.
    fn reboot(&mut self) -> Option<SwapType> {
        let primary = core::mem::replace(&mut self.pair.primary, area(1));
        let secondary = core::mem::replace(&mut self.pair.secondary, area(1));
        let mut slots = Slots {
            primary,
            secondary,
            scratch: self.scratch.take().unwrap_or_else(|| area(3)),
        };
        let public = key().public_key();
        let config = Config {
            public_key: &public,
            downgrade_prevention: false,
        };
        let decision = swap::boot_go(&mut slots, &config, &mut |_| {}).unwrap();
        self.pair.primary = slots.primary;
        self.pair.secondary = slots.secondary;
        self.scratch = Some(slots.scratch);
        // A reset forgets an upload under way.
        self.server = Server::new(Groups { os: true, image: true }, 2048);
        decision.swapped
    }
}

/// Enough of a value to look at.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Unsigned(u64),
    Bytes(Vec<u8>),
    Text(String),
    Bool(bool),
    Other,
}

fn value(decoder: &mut Decoder) -> Value {
    match decoder.item().unwrap() {
        Item::Unsigned(value) => Value::Unsigned(value),
        Item::Bytes(bytes) => Value::Bytes(bytes.to_vec()),
        Item::Text(text) => Value::Text(text.into()),
        Item::Bool(value) => Value::Bool(value),
        _ => Value::Other,
    }
}

fn find(map: &[u8], wanted: &str) -> Option<Value> {
    let mut found = None;
    Decoder::new(map)
        .map(|key, decoder| {
            if key == wanted {
                found = Some(value(decoder));
                return Ok(true);
            }
            Ok(false)
        })
        .unwrap();
    found
}

fn parse_list(map: &[u8]) -> Vec<SlotState> {
    let mut decoder = Decoder::new(map);
    let mut out = Vec::new();
    let mut split = None;
    decoder
        .map(|key, decoder| {
            match key {
                "images" => {
                    let Item::Array(Some(count)) = decoder.item()? else {
                        panic!("not an array")
                    };
                    for _ in 0..count {
                        let mut state = SlotState {
                            slot: 9,
                            version: Version::default(),
                            hash: [0; 32],
                            bootable: false,
                            pending: false,
                            confirmed: false,
                            active: false,
                            permanent: false,
                        };
                        let mut keys = 0;
                        decoder.map(|key, decoder| {
                            keys += 1;
                            match (key, value(decoder)) {
                                ("slot", Value::Unsigned(slot)) => state.slot = slot as u8,
                                ("version", Value::Text(text)) => state.version = Version::parse(&text).unwrap(),
                                ("hash", Value::Bytes(hash)) => state.hash = hash.try_into().unwrap(),
                                ("bootable", Value::Bool(flag)) => state.bootable = flag,
                                ("pending", Value::Bool(flag)) => state.pending = flag,
                                ("confirmed", Value::Bool(flag)) => state.confirmed = flag,
                                ("active", Value::Bool(flag)) => state.active = flag,
                                ("permanent", Value::Bool(flag)) => state.permanent = flag,
                                other => panic!("{other:?}"),
                            }
                            Ok(true)
                        })?;
                        assert_eq!(keys, 8);
                        out.push(state);
                    }
                }
                "splitStatus" => split = Some(decoder.read_unsigned()?),
                other => panic!("{other}"),
            }
            Ok(true)
        })
        .unwrap();
    assert_eq!(split, Some(0));
    out
}

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes)
}

/// The hash `img_mgmt` names an image by: its SHA256 TLV, of everything up to the TLVs.
fn named(image: &[u8]) -> [u8; 32] {
    let header = image::Header::parse(image[..32].try_into().unwrap()).unwrap();
    sha(&image[..header.hashed_end().unwrap()])
}

#[test]
fn echo_and_parameters() {
    let mut rig = Rig::new();
    let (header, map, action) = rig.ask(Op::Write, smp::group::OS, 0, |e| {
        e.map(1)?.text("d")?.text("hello").map(|_| ())
    });
    assert_eq!(
        (header.op, find(&map, "r"), action),
        (Op::WriteResponse, Some(Value::Text("hello".into())), Action::None)
    );
    let (header, map, _) = rig.ask(Op::Read, smp::group::OS, 6, |e| e.map(0).map(|_| ()));
    assert_eq!(header.op, Op::ReadResponse);
    assert_eq!(
        (find(&map, "buf_size"), find(&map, "buf_count")),
        (Some(Value::Unsigned(2048)), Some(Value::Unsigned(1)))
    );
    // Without "d", and with "d" not text.
    assert_eq!(
        rig.rc(Op::Write, smp::group::OS, 0, |e| e.map(0).map(|_| ())),
        Some(Rc::Invalid as u64)
    );
    assert_eq!(
        rig.rc(Op::Write, smp::group::OS, 0, |e| e
            .map(1)?
            .text("d")?
            .unsigned(1)
            .map(|_| ())),
        Some(Rc::Invalid as u64)
    );
}

#[test]
fn reset_answers_first() {
    let mut rig = Rig::new();
    let (_, map, action) = rig.ask(Op::Write, smp::group::OS, 5, |e| e.map(0).map(|_| ()));
    assert_eq!((map, action), (vec![0xa0], Action::Reset));
}

#[test]
fn what_is_not_served_says_so() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.rc(Op::Read, 64, 0, |e| e.map(0).map(|_| ())),
        Some(Rc::NotSupported as u64)
    );
    assert_eq!(
        rig.rc(Op::Read, smp::group::OS, 5, |e| e.map(0).map(|_| ())),
        Some(Rc::NotSupported as u64)
    );
    rig.server = Server::new(Groups { os: true, image: false }, 2048);
    assert_eq!(
        rig.rc(Op::Read, smp::group::IMAGE, 0, |e| e.map(0).map(|_| ())),
        Some(Rc::NotSupported as u64)
    );
    // Not CBOR at all.
    let request = [2u8, 0, 0, 2, 0, 0, 1, 0, 0xff, 0xff];
    let mut response = [0; 64];
    let (size, _) = Server::new(Groups { os: true, image: true }, 64).handle(&mut rig.pair, &request, &mut response);
    assert_eq!(&response[8..size], &[0xa1, 0x62, b'r', b'c', Rc::Invalid as u8]);
    // A header saying there's more than there is.
    let request = [0u8, 0, 0, 9, 0, 1, 1, 0, 0xa0];
    let (size, _) = Server::new(Groups { os: true, image: true }, 64).handle(&mut rig.pair, &request, &mut response);
    assert_eq!(&response[8..size], &[0xa1, 0x62, b'r', b'c', Rc::Invalid as u8]);
}

#[test]
fn the_running_image_is_listed() {
    let mut rig = Rig::new();
    let list = rig.list();
    assert_eq!(list.len(), 1);
    let first = image(V1, 5000);
    assert_eq!(
        list[0],
        SlotState {
            slot: 0,
            version: V1,
            hash: named(&first),
            bootable: true,
            pending: false,
            confirmed: true,
            active: true,
            permanent: false
        }
    );
}

#[test]
fn upload_test_boot_confirm() {
    let mut rig = Rig::new();
    let new = image(V2, 9000);
    assert_eq!(rig.upload(&new, 333, Some(sha(&new))), None);
    let list = rig.list();
    assert_eq!(list.len(), 2);
    assert_eq!(
        (list[1].slot, list[1].version, list[1].hash, list[1].pending),
        (1, V2, named(&new), false)
    );
    // Testing it.
    let (rc, list) = rig.set(Some(named(&new)), false);
    assert_eq!(rc, None);
    assert!(list[1].pending && !list[1].permanent);
    // The bootloader swaps them; the new one runs, unconfirmed, and the old is what it would go back to.
    assert_eq!(rig.reboot(), Some(SwapType::Test));
    let list = rig.list();
    assert_eq!((list[0].version, list[0].confirmed, list[0].active), (V2, false, true));
    assert_eq!((list[1].version, list[1].confirmed, list[1].pending), (V1, true, false));
    // Nothing can be uploaded over the image to go back to.
    assert_eq!(rig.upload(&image(V2, 100), 100, None), Some(Rc::BadState as u64));
    assert_eq!(
        rig.rc(Op::Write, smp::group::IMAGE, 5, |e| e.map(0).map(|_| ())),
        Some(Rc::BadState as u64)
    );
    // Confirmed, it stays.
    let (rc, list) = rig.set(None, true);
    assert_eq!(rc, None);
    assert!(list[0].confirmed);
    assert_eq!(rig.reboot(), None);
    assert_eq!(rig.list()[0].version, V2);
}

#[test]
fn unconfirmed_goes_back() {
    let mut rig = Rig::new();
    let new = image(V2, 3000);
    rig.upload(&new, 1000, None);
    rig.set(Some(named(&new)), false);
    assert_eq!(rig.reboot(), Some(SwapType::Test));
    assert_eq!(rig.reboot(), Some(SwapType::Revert));
    let list = rig.list();
    assert_eq!((list[0].version, list[0].confirmed), (V1, true));
}

#[test]
fn permanent_by_confirming_the_secondary() {
    let mut rig = Rig::new();
    let new = image(V2, 3000);
    rig.upload(&new, 1000, None);
    let (_, list) = rig.set(Some(named(&new)), true);
    assert!(list[1].pending && list[1].permanent);
    assert_eq!(rig.reboot(), Some(SwapType::Perm));
    assert_eq!(rig.reboot(), None);
    assert!(rig.list()[0].confirmed);
}

#[test]
fn uploads_carry_on_from_where_they_got_to() {
    let mut rig = Rig::new();
    let new = image(V2, 2000);
    let (_, map, _) = rig.ask(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(3)?
            .text("off")?
            .unsigned(0)?
            .text("data")?
            .bytes(&new[..500])?
            .text("len")?
            .unsigned(new.len() as u64)
            .map(|_| ())
    });
    assert_eq!(find(&map, "off"), Some(Value::Unsigned(500)));
    // Sent again, from a client that missed the answer.
    let (_, map, _) = rig.ask(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(2)?
            .text("off")?
            .unsigned(100)?
            .text("data")?
            .bytes(&new[100..600])
            .map(|_| ())
    });
    assert_eq!(find(&map, "off"), Some(Value::Unsigned(500)));
    let (_, map, _) = rig.ask(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(2)?
            .text("off")?
            .unsigned(500)?
            .text("data")?
            .bytes(&new[500..])
            .map(|_| ())
    });
    assert_eq!(find(&map, "off"), Some(Value::Unsigned(new.len() as u64)));
    assert_eq!(rig.list()[1].hash, named(&new));
}

#[test]
fn uploads_that_arrive_wrong_are_not_kept() {
    let mut rig = Rig::new();
    let new = image(V2, 2000);
    assert_eq!(rig.upload(&new, 700, Some([0; 32])), Some(Rc::Corrupt as u64));
    assert_eq!(rig.list().len(), 1);
    let mut changed = new.clone();
    changed[1000] ^= 1;
    assert_eq!(rig.upload(&changed, 700, None), Some(Rc::Corrupt as u64));
    assert_eq!(rig.list().len(), 1);
    // Not an image, too big, no length, past its length.
    assert_eq!(rig.upload(&[0; 64], 64, None), Some(Rc::Invalid as u64));
    let rc = rig.rc(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(3)?
            .text("off")?
            .unsigned(0)?
            .text("data")?
            .bytes(&new[..64])?
            .text("len")?
            .unsigned(7 * SECTOR as u64 + 1)
            .map(|_| ())
    });
    assert_eq!(rc, Some(Rc::Invalid as u64));
    let rc = rig.rc(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(2)?
            .text("off")?
            .unsigned(0)?
            .text("data")?
            .bytes(&new[..64])
            .map(|_| ())
    });
    assert_eq!(rc, Some(Rc::Invalid as u64));
    let rc = rig.rc(Op::Write, smp::group::IMAGE, 1, |e| {
        e.map(3)?
            .text("off")?
            .unsigned(0)?
            .text("data")?
            .bytes(&new[..64])?
            .text("len")?
            .unsigned(32)
            .map(|_| ())
    });
    assert_eq!(rc, Some(Rc::Invalid as u64));
    // Damaged images aren't asked for, and nothing unknown is.
    assert_eq!(rig.set(Some([1; 32]), false).0, Some(Rc::NoEntry as u64));
    assert_eq!(rig.set(None, false).0, Some(Rc::Invalid as u64));
    assert_eq!(
        rig.set(Some(named(&image(V1, 5000))), false).0,
        Some(Rc::BadState as u64)
    );
}

#[test]
fn a_damaged_secondary_is_not_asked_for() {
    let mut rig = Rig::new();
    let mut new = image(V2, 2000);
    let hash = named(&new);
    new[500] ^= 1;
    put(&mut rig.pair.secondary, &new);
    assert_eq!(rig.set(Some(hash), false).0, Some(Rc::Corrupt as u64));
    assert_eq!(trailer::read(&mut rig.pair.secondary).unwrap().magic, Magic::Unset);
}

#[test]
fn erasing_the_secondary() {
    let mut rig = Rig::new();
    rig.upload(&image(V2, 2000), 1000, None);
    assert_eq!(rig.list().len(), 2);
    let (_, map, _) = rig.ask(Op::Write, smp::group::IMAGE, 5, |e| e.map(0).map(|_| ()));
    assert_eq!(map, vec![0xa0]);
    assert_eq!(rig.list().len(), 1);
}
