//! The groups against models of what they serve, with requests as a client lays them out.

extern crate std;

use super::*;
use crate::cbor::Item;
use crate::mgmt::{Action, answer};
use crate::smp::HEADER_LEN;
use hermes_crypto::hash::Sha256;
use std::collections::BTreeMap;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

#[derive(Default)]
struct Disk {
    files: BTreeMap<String, Vec<u8>>,
    writes: usize,
}

impl Files for Disk {
    fn size(&mut self, path: &str) -> Result<usize, Rc> {
        self.files.get(path).map(Vec::len).ok_or(Rc::NoEntry)
    }

    fn read(&mut self, path: &str, offset: usize, out: &mut [u8]) -> Result<usize, Rc> {
        let file = self.files.get(path).ok_or(Rc::NoEntry)?;
        let n = out.len().min(file.len().saturating_sub(offset));
        out[..n].copy_from_slice(&file[offset..offset + n]);
        Ok(n)
    }

    fn write(&mut self, path: &str, offset: usize, data: &[u8]) -> Result<(), Rc> {
        self.writes += 1;
        let file = self.files.entry(path.to_string()).or_default();
        if offset == 0 {
            file.clear();
        }
        assert_eq!(offset, file.len(), "the group writes in order");
        file.extend_from_slice(data);
        Ok(())
    }
}

#[derive(Default)]
struct Store {
    values: BTreeMap<String, Vec<u8>>,
    commits: usize,
}

impl Settings for Store {
    fn get(&mut self, name: &str, out: &mut [u8]) -> Result<usize, Rc> {
        let value = self.values.get(name).ok_or(Rc::NoEntry)?;
        if value.len() > out.len() {
            return Err(Rc::TooBig);
        }
        out[..value.len()].copy_from_slice(value);
        Ok(value.len())
    }
    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), Rc> {
        self.values.insert(name.to_string(), value.to_vec());
        Ok(())
    }
    fn delete(&mut self, name: &str) -> Result<(), Rc> {
        self.values.remove(name).map(|_| ()).ok_or(Rc::NoEntry)
    }
    fn commit(&mut self) -> Result<(), Rc> {
        self.commits += 1;
        Ok(())
    }
    fn load(&mut self) -> Result<(), Rc> {
        Ok(())
    }
    fn save(&mut self) -> Result<(), Rc> {
        Ok(())
    }
}

struct Counters;

impl Stats for Counters {
    fn groups(&mut self, each: &mut dyn FnMut(&str)) {
        each("net");
        each("kernel");
    }
    fn fields(&mut self, group: &str, each: &mut dyn FnMut(&str, u64)) -> Result<(), Rc> {
        match group {
            "net" => {
                each("rx", 5);
                each("tx", 7);
                Ok(())
            }
            "kernel" => {
                each("uptime_ms", 1000);
                Ok(())
            }
            _ => Err(Rc::NoEntry),
        }
    }
}

struct Echo(String);

impl Shell for Echo {
    fn exec(&mut self, argv: &[&str]) -> (&[u8], i32) {
        self.0 = if argv[0] == "long" {
            // Two-byte characters, past what an answer of 1024 bytes has room for.
            "\u{e9}".repeat(600)
        } else {
            argv.join(" ")
        };
        (self.0.as_bytes(), argv.len() as i32)
    }
}

/// CBOR as a client would send it, from a few kinds of values.
enum V<'a> {
    U(u64),
    B(&'a [u8]),
    T(&'a str),
    A(&'a [&'a str]),
}

fn body(pairs: &[(&str, V)]) -> Vec<u8> {
    let mut out = vec![0; 2048];
    let mut e = Encoder::new(&mut out);
    e.map(pairs.len()).unwrap();
    for (key, value) in pairs {
        e.text(key).unwrap();
        match value {
            V::U(v) => e.unsigned(*v).unwrap(),
            V::B(v) => e.bytes(v).unwrap(),
            V::T(v) => e.text(v).unwrap(),
            V::A(v) => {
                e.array(v.len()).unwrap();
                for item in *v {
                    e.text(item).unwrap();
                }
                &mut e
            }
        };
    }
    let n = e.len();
    out.truncate(n);
    out
}

/// What came back: each key and its value, as items, nested maps and arrays flattened to their first level.
#[derive(Debug, PartialEq)]
enum Got {
    U(u64),
    I(i64),
    B(Vec<u8>),
    T(String),
    Other,
}

fn decode(bytes: &[u8]) -> BTreeMap<String, Got> {
    let mut map = BTreeMap::new();
    Decoder::new(bytes)
        .map(|key, d| {
            let value = match d.item()? {
                Item::Unsigned(v) => Got::U(v),
                item @ Item::Negative(_) => Got::I(item.as_i64().unwrap()),
                Item::Bytes(b) => Got::B(b.to_vec()),
                Item::Text(t) => Got::T(t.to_string()),
                // A map or an array: what follows isn't read here.
                _ => Got::Other,
            };
            map.insert(key.to_string(), value);
            Ok(true)
        })
        .ok();
    map
}

struct Rig {
    state: State,
    disk: Disk,
    store: Store,
    seq: u8,
}

impl Rig {
    fn new() -> Self {
        Self {
            state: State::new(),
            disk: Disk::default(),
            store: Store::default(),
            seq: 0,
        }
    }

    /// The answer's raw body.
    fn raw(&mut self, op: Op, group_id: u16, id: u8, payload: &[u8]) -> Vec<u8> {
        self.seq = self.seq.wrapping_add(1);
        let header = Header {
            op,
            version: 1,
            flags: 0,
            length: payload.len() as u16,
            group: group_id,
            seq: self.seq,
            id,
        };
        let mut request = header.to_bytes().to_vec();
        request.extend_from_slice(payload);
        let mut response = vec![0; 1024];
        let mut counters = Counters;
        let mut echo = Echo(String::new());
        let mut handlers = Handlers {
            files: Some(&mut self.disk),
            settings: Some(&mut self.store),
            stats: Some(&mut counters),
            shell: Some(&mut echo),
        };
        let state = &mut self.state;
        let (n, action) = answer(&request, &mut response, |header, payload, out, _| {
            state.dispatch(&mut handlers, header, payload, out)
        });
        assert_eq!(action, Action::None);
        let back = Header::parse(&response[..n]).unwrap();
        assert_eq!(back.seq, self.seq);
        assert_eq!(back.group, group_id);
        response[HEADER_LEN..n].to_vec()
    }

    fn ask(&mut self, op: Op, group_id: u16, id: u8, pairs: &[(&str, V)]) -> BTreeMap<String, Got> {
        decode(&self.raw(op, group_id, id, &body(pairs)))
    }

    fn rc(&mut self, op: Op, group_id: u16, id: u8, pairs: &[(&str, V)]) -> u64 {
        match self.ask(op, group_id, id, pairs).get("rc") {
            Some(Got::U(rc)) => *rc,
            other => panic!("no rc: {other:?}"),
        }
    }

    fn upload(&mut self, name: &str, data: &[u8], piece: usize) {
        let mut off = 0;
        loop {
            let end = (off + piece).min(data.len());
            let mut pairs = vec![
                ("name", V::T(name)),
                ("off", V::U(off as u64)),
                ("data", V::B(&data[off..end])),
            ];
            if off == 0 {
                pairs.push(("len", V::U(data.len() as u64)));
            }
            let got = self.ask(Op::Write, group::FS, 0, &pairs);
            assert_eq!(got.get("off"), Some(&Got::U(end as u64)), "{got:?}");
            off = end;
            if off == data.len() {
                return;
            }
        }
    }
}

fn data(length: usize) -> Vec<u8> {
    (0..length).map(|i| (i * 31 + 7) as u8).collect()
}

#[test]
fn upload_download_status_and_hash() {
    let mut rig = Rig::new();
    let content = data(1500);
    rig.upload("/ram/A.BIN", &content, 300);
    assert_eq!(rig.disk.files["/ram/A.BIN"], content);

    let got = rig.ask(Op::Read, group::FS, 1, &[("name", V::T("/ram/A.BIN"))]);
    assert_eq!(got["len"], Got::U(1500));

    let mut back = Vec::new();
    loop {
        let got = rig.ask(
            Op::Read,
            group::FS,
            0,
            &[("name", V::T("/ram/A.BIN")), ("off", V::U(back.len() as u64))],
        );
        assert_eq!(got["off"], Got::U(back.len() as u64));
        if back.is_empty() {
            assert_eq!(got["len"], Got::U(1500));
        } else {
            assert!(!got.contains_key("len"));
        }
        let Got::B(chunk) = &got["data"] else { panic!() };
        if chunk.is_empty() {
            break;
        }
        back.extend_from_slice(chunk);
    }
    assert_eq!(back, content);

    let got = rig.ask(
        Op::Read,
        group::FS,
        2,
        &[("name", V::T("/ram/A.BIN")), ("type", V::T("sha256"))],
    );
    let mut sha = Sha256::new();
    sha.update(&content);
    assert_eq!(got["output"], Got::B(sha.finish().to_vec()));
    assert_eq!(got["len"], Got::U(1500));
    let got = rig.ask(
        Op::Read,
        group::FS,
        2,
        &[("name", V::T("/ram/A.BIN")), ("off", V::U(100)), ("len", V::U(200))],
    );
    assert_eq!(got["type"], Got::T("crc32".to_string()));
    assert_eq!(
        got["output"],
        Got::U(u64::from(hermes_kcore::crc::crc32_ieee(&content[100..300])))
    );
}

#[test]
fn offsets_and_lengths_are_held_to() {
    let mut rig = Rig::new();
    let content = data(100);
    let first = [
        ("name", V::T("/ram/B.BIN")),
        ("off", V::U(0)),
        ("data", V::B(&content[..40])),
        ("len", V::U(100)),
    ];
    assert_eq!(rig.ask(Op::Write, group::FS, 0, &first)["off"], Got::U(40));
    // A piece for somewhere else gives the upload up, as Zephyr's does: MGMT_ERR_EUNKNOWN, where it had got to as
    // `len`, nothing written, and the next piece refused.
    let writes = rig.disk.writes;
    let stray = [
        ("name", V::T("/ram/B.BIN")),
        ("off", V::U(70)),
        ("data", V::B(&content[70..])),
    ];
    let got = rig.ask(Op::Write, group::FS, 0, &stray);
    assert_eq!(
        (got.get("rc"), got.get("len")),
        (Some(&Got::U(Rc::Unknown as u64)), Some(&Got::U(40)))
    );
    assert_eq!(rig.disk.writes, writes);
    let resume = [
        ("name", V::T("/ram/B.BIN")),
        ("off", V::U(40)),
        ("data", V::B(&content[40..50])),
    ];
    assert_eq!(rig.rc(Op::Write, group::FS, 0, &resume), Rc::BadState as u64);
    rig.ask(Op::Write, group::FS, 0, &first);
    // Past the length the first piece gave: refused, and the upload's over.
    let over = [
        ("name", V::T("/ram/B.BIN")),
        ("off", V::U(40)),
        ("data", V::B(&[0; 61])),
    ];
    assert_eq!(rig.rc(Op::Write, group::FS, 0, &over), Rc::Invalid as u64);
    let next = [
        ("name", V::T("/ram/B.BIN")),
        ("off", V::U(40)),
        ("data", V::B(&content[40..])),
    ];
    assert_eq!(rig.rc(Op::Write, group::FS, 0, &next), Rc::BadState as u64);
    // A first piece with no length, and another file's piece in the middle of an upload.
    let no_len = [
        ("name", V::T("/ram/C.BIN")),
        ("off", V::U(0)),
        ("data", V::B(&content[..10])),
    ];
    assert_eq!(rig.rc(Op::Write, group::FS, 0, &no_len), Rc::Invalid as u64);
    rig.ask(Op::Write, group::FS, 0, &first);
    let other = [
        ("name", V::T("/ram/D.BIN")),
        ("off", V::U(40)),
        ("data", V::B(&content[40..])),
    ];
    assert_eq!(rig.rc(Op::Write, group::FS, 0, &other), Rc::BadState as u64);
    // A download from past the end.
    rig.upload("/ram/E.BIN", &content, 64);
    // One past the end is refused for being past it, by its rc, as a hash from there is.
    let past = [("name", V::T("/ram/E.BIN")), ("off", V::U(101))];
    assert_eq!(rig.rc(Op::Read, group::FS, 0, &past), Rc::Invalid as u64);
    assert_eq!(rig.rc(Op::Read, group::FS, 2, &past), Rc::Invalid as u64);
    let at_end = [("name", V::T("/ram/E.BIN")), ("off", V::U(100))];
    assert_eq!(rig.ask(Op::Read, group::FS, 0, &at_end)["data"], Got::B(Vec::new()));
    // A missing file.
    assert_eq!(
        rig.rc(Op::Read, group::FS, 1, &[("name", V::T("/ram/NONE"))]),
        Rc::NoEntry as u64
    );
}

#[test]
fn paths_that_leave_where_they_say_are_refused() {
    let mut rig = Rig::new();
    let long = std::format!("/{}", "a".repeat(PATH_LEN));
    for name in [
        "ram/A",
        "/",
        "/ram/../etc",
        "/ram/./A",
        "/ram//A",
        "../A",
        "/ram/A/..",
        "/ram\\..\\A",
        long.as_str(),
    ] {
        let pairs = [
            ("name", V::T(name)),
            ("off", V::U(0)),
            ("data", V::B(b"x")),
            ("len", V::U(1)),
        ];
        assert_eq!(rig.rc(Op::Write, group::FS, 0, &pairs), Rc::Invalid as u64, "{name}");
        assert_eq!(
            rig.rc(Op::Read, group::FS, 1, &[("name", V::T(name))]),
            Rc::Invalid as u64,
            "{name}"
        );
        assert_eq!(
            rig.rc(Op::Read, group::FS, 2, &[("name", V::T(name))]),
            Rc::Invalid as u64,
            "{name}"
        );
        let read = [("name", V::T(name)), ("off", V::U(0))];
        assert_eq!(rig.rc(Op::Read, group::FS, 0, &read), Rc::Invalid as u64, "{name}");
    }
    assert_eq!(rig.disk.writes, 0);
    assert!(path_allowed("/ram/dir/A.TXT"));
    assert!(path_allowed("/ram/..A"));
}

#[test]
fn settings_stats_and_the_shell() {
    let mut rig = Rig::new();
    let write = [("name", V::T("app/mode")), ("val", V::B(b"fast"))];
    assert!(rig.ask(Op::Write, group::SETTINGS, 0, &write).is_empty());
    let got = rig.ask(Op::Read, group::SETTINGS, 0, &[("name", V::T("app/mode"))]);
    assert_eq!(got["val"], Got::B(b"fast".to_vec()));
    // Too small a max_size for the value.
    let small = [("name", V::T("app/mode")), ("max_size", V::U(2))];
    assert_eq!(rig.rc(Op::Read, group::SETTINGS, 0, &small), Rc::TooBig as u64);
    // As much as there's room for, and more, which is answered with how much that is.
    for (asked, told) in [(256, None), (257, Some(&Got::U(256))), (u64::MAX, Some(&Got::U(256)))] {
        let got = rig.ask(
            Op::Read,
            group::SETTINGS,
            0,
            &[("name", V::T("app/mode")), ("max_size", V::U(asked))],
        );
        assert_eq!(
            (&got["val"], got.get("max_size")),
            (&Got::B(b"fast".to_vec()), told),
            "{asked}"
        );
    }
    rig.ask(Op::Write, group::SETTINGS, 2, &[]);
    assert_eq!(rig.store.commits, 1);
    rig.ask(Op::Write, group::SETTINGS, 1, &[("name", V::T("app/mode"))]);
    assert_eq!(
        rig.rc(Op::Read, group::SETTINGS, 0, &[("name", V::T("app/mode"))]),
        Rc::NoEntry as u64
    );
    assert_eq!(
        rig.rc(Op::Read, group::SETTINGS, 0, &[("name", V::T(""))]),
        Rc::Invalid as u64
    );

    let raw = rig.raw(Op::Read, group::STAT, 1, &body(&[]));
    let mut d = Decoder::new(&raw);
    assert_eq!(d.item().unwrap(), Item::Map(Some(1)));
    assert_eq!(d.read_text().unwrap(), "stat_list");
    assert_eq!(d.item().unwrap(), Item::Array(Some(2)));
    assert_eq!((d.read_text().unwrap(), d.read_text().unwrap()), ("net", "kernel"));

    let raw = rig.raw(Op::Read, group::STAT, 0, &body(&[("name", V::T("net"))]));
    let mut d = Decoder::new(&raw);
    assert_eq!(d.item().unwrap(), Item::Map(Some(2)));
    assert_eq!((d.read_text().unwrap(), d.read_text().unwrap()), ("name", "net"));
    assert_eq!(d.read_text().unwrap(), "fields");
    assert_eq!(d.item().unwrap(), Item::Map(Some(2)));
    assert_eq!((d.read_text().unwrap(), d.read_unsigned().unwrap()), ("rx", 5));
    assert_eq!((d.read_text().unwrap(), d.read_unsigned().unwrap()), ("tx", 7));
    assert_eq!(
        rig.rc(Op::Read, group::STAT, 0, &[("name", V::T("none"))]),
        Rc::NoEntry as u64
    );

    let got = rig.ask(Op::Write, group::SHELL, 0, &[("argv", V::A(&["kernel", "uptime"]))]);
    assert_eq!(got["o"], Got::T("kernel uptime".to_string()));
    assert_eq!(got["ret"], Got::U(2));
    // Cut to what the answer has room for, and before a character rather than in the middle of one.
    let got = rig.ask(Op::Write, group::SHELL, 0, &[("argv", V::A(&["long"]))]);
    let Got::T(text) = &got["o"] else { panic!("{got:?}") };
    assert!(text.len() > 512 && text.len() < 1024, "{}", text.len());
    assert!(text.chars().all(|c| c == '\u{e9}'));
    assert_eq!(utf8_prefix("a\u{e9}".as_bytes(), 2), "a");
    assert_eq!(utf8_prefix("a\u{e9}".as_bytes(), 3), "a\u{e9}");
    assert_eq!(utf8_prefix(b"ab", 9), "ab");
    assert_eq!(
        rig.rc(Op::Write, group::SHELL, 0, &[("argv", V::A(&[]))]),
        Rc::Invalid as u64
    );
}

#[test]
fn a_group_not_served_is_not_supported() {
    let mut state = State::new();
    let mut handlers = Handlers {
        files: None,
        settings: None,
        stats: None,
        shell: None,
    };
    for group_id in [group::FS, group::SETTINGS, group::STAT, group::SHELL] {
        let header = Header {
            op: Op::Read,
            version: 1,
            flags: 0,
            length: 1,
            group: group_id,
            seq: 0,
            id: 0,
        };
        let mut request = header.to_bytes().to_vec();
        request.push(0xa0);
        let mut response = [0; 64];
        let (n, _) = answer(&request, &mut response, |h, p, o, _| {
            state.dispatch(&mut handlers, h, p, o)
        });
        assert_eq!(decode(&response[HEADER_LEN..n])["rc"], Got::U(Rc::NotSupported as u64));
    }
}
