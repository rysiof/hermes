//! The libraries that are plain code, on the real CPU. Their logic is tested on the host against models. What
//! can only be seen here is whether the word size, alignment and lack of atomics or hardware division
//! change anything, so it's one known answer each.
#![no_std]
#![no_main]

use hermes::smf::{Flow, Smf, State};
use hermes::{
    base64, bitarray, cobs, getopt, hash, hash_map, hex, json, min_heap, rb, timeutil, utf8, uuid, winstream,
};

/// What the machine below did, a letter for each action.
struct Log {
    text: [u8; 24],
    length: usize,
    lit: bool,
}

fn did(sm: &mut Smf<Log>, what: u8) {
    let log = &mut sm.data;
    log.text[log.length] = what;
    log.length += 1;
}

// A lamp that's off, or on in one of two colours: ON is entered through its first colour, RED.
static OFF: State<Log> = State::new().entry(|sm| did(sm, b'o')).run(|sm| {
    if sm.data.lit {
        sm.set_state(&ON);
    }
    Flow::Handled
});
static ON: State<Log> = State::new()
    .entry(|sm| did(sm, b'N'))
    .run(|sm| {
        did(sm, b'n');
        if !sm.data.lit {
            sm.set_state(&OFF);
        }
        Flow::Handled
    })
    .exit(|sm| did(sm, b'X'))
    .initial(&RED);
static RED: State<Log> = State::new()
    .entry(|sm| did(sm, b'R'))
    .run(|sm| {
        sm.set_state(&BLUE);
        Flow::Handled
    })
    .exit(|sm| did(sm, b'r'))
    .parent(&ON);
static BLUE: State<Log> = State::new()
    .entry(|sm| did(sm, b'B'))
    .run(|_| Flow::Propagate)
    .exit(|sm| did(sm, b'b'))
    .parent(&ON);

hermes::ktest! {
    fn base64_cobs_and_hex() {
        let mut out = [0; 16];
        let n = base64::encode(b"foobar", &mut out).unwrap();
        assert_eq!(&out[..n], b"Zm9vYmFy");
        let n = base64::decode(b"Zm9vYg==", &mut out).unwrap();
        assert_eq!(&out[..n], b"foob");
        let n = cobs::encode(&[0x11, 0x22, 0, 0x33], &mut out, 0, true).unwrap();
        assert_eq!(&out[..n], &[3, 0x11, 0x22, 2, 0x33, 0]);
        let mut back = [0; 4];
        assert_eq!(cobs::decode(&out[..n], &mut back, 0, true), Ok(4));
        assert_eq!(back, [0x11, 0x22, 0, 0x33]);
        assert_eq!(hex::hex2bin(b"deadBEEF", &mut out), Ok(4));
        assert_eq!(&out[..4], &[0xde, 0xad, 0xbe, 0xef]);
    }

    fn hashes_and_uuid_and_utf8() {
        assert_eq!(hash::fnv1a32(b"foobar"), 0xbf9c_f968);
        assert_eq!(hash::murmur3_32(b"test", 0), 0xba6b_d213);
        let id = uuid::Uuid::parse("6ba7b810-9dad-11d1-80b4-00c04fd430c8").unwrap();
        assert_eq!(id.version(), 1);
        assert_eq!(utf8::trunc("a€".as_bytes().split_at(3).0), 1);
    }

    // 64-bit division and 128-bit arithmetic come from the compiler's library on small targets.
    fn time_arithmetic() {
        let date = timeutil::gmtime(4_107_542_400);
        assert_eq!((date.year, date.month, date.day), (2100, 3, 1));
        assert_eq!(timeutil::timegm(&date), 4_107_542_400);
        assert_eq!(timeutil::gmtime(-1).year, 1969);
        let mut sync = timeutil::SyncState::new(1000, 1_000_000);
        sync.update(timeutil::SyncInstant { reference: 5000, local: 7000 }).unwrap();
        sync.update(timeutil::SyncInstant { reference: 105_000, local: 100_017_000 }).unwrap();
        let skew = sync.estimate_skew_ppb().unwrap();
        assert_eq!(skew, 100_000);
        sync.set_skew_ppb(skew).unwrap();
        assert_eq!(sync.reference_from_local(100_017_000), Ok(105_000));
    }

    fn collections() {
        let mut map = hash_map::HashMap::<u32, u32, 8>::new();
        for key in 0..8 {
            assert_eq!(map.insert(key, key * 2), Ok(None));
        }
        assert_eq!(map.insert(9, 9), Err((9, 9)));
        assert_eq!(map.remove(&3), Some(6));
        assert_eq!(map.get(&7), Some(&14));

        let mut tree = rb::RbTree::<u32, u32, 16>::new();
        for key in [5, 1, 9, 3, 7] {
            tree.insert(key, key).unwrap();
        }
        tree.remove(&5).unwrap();
        let mut keys = [0; 4];
        tree.iter().zip(keys.iter_mut()).for_each(|((key, _), slot)| *slot = *key);
        assert_eq!(keys, [1, 3, 7, 9]);

        let mut heap = min_heap::MinHeap::<u64, 4>::new();
        heap.push(3 << 40).unwrap();
        heap.push(1 << 40).unwrap();
        assert_eq!(heap.pop(), Some(1 << 40));

        let mut stream = winstream::Winstream::<4>::new();
        stream.write(b"abcdef");
        let mut at = 0;
        let mut out = [0; 4];
        assert_eq!(stream.read(&mut at, &mut out).lost, 2);
        assert_eq!(&out, b"cdef");
    }

    // Runs that cross words, which an allocator of blocks would find.
    fn bits_in_regions() {
        let mut bits = bitarray::BitArray::<3>::new(70);
        assert_eq!(bits.alloc(30), Ok(0));
        assert_eq!(bits.alloc(36), Ok(30));
        assert_eq!(bits.alloc(5), Err(bitarray::BitArrayError::NoSpace));
        assert_eq!(bits.alloc(4), Ok(66));
        assert_eq!(bits.popcount(), 70);
        assert_eq!(bits.free(29, 36), Ok(()));
        assert_eq!(bits.free(29, 1), Err(bitarray::BitArrayError::WrongState));
        assert_eq!((bits.test(28), bits.test(64), bits.test(65)), (Ok(true), Ok(false), Ok(true)));
        assert_eq!(bits.popcount_region(28, 38), Ok(2));
        assert_eq!(bits.test(70), Err(bitarray::BitArrayError::OutOfRange));
        assert_eq!(bits.alloc(36), Ok(29));
    }

    // Function pointers in statics that point at each other, which a small target's linker has to place.
    fn a_state_machine_with_a_parent_state() {
        let mut lamp = Smf::new(Log { text: [0; 24], length: 0, lit: false });
        lamp.set_initial(&OFF);
        assert_eq!(lamp.run_state(), 0);
        lamp.data.lit = true;
        for _ in 0..3 {
            assert_eq!(lamp.run_state(), 0);
        }
        lamp.data.lit = false;
        assert_eq!(lamp.run_state(), 0);
        assert!(lamp.is_in(&OFF) && !lamp.is_in(&ON));
        lamp.set_terminate(-3);
        assert_eq!(lamp.run_state(), -3);
        // Off; on, through red; blue without leaving on; on's own run twice, the second of them turning it off.
        assert_eq!(&lamp.data.text[..lamp.data.length], b"oNRrBnnbXo");
    }

    fn json_with_floats_on_a_cpu_that_may_have_none() {
        let mut out = [0; 64];
        let mut writer = json::Writer::new(&mut out);
        writer.begin_object().unwrap();
        writer.key("t").unwrap();
        writer.float(21.5).unwrap();
        writer.key("n").unwrap();
        writer.int(i64::MIN).unwrap();
        writer.end_object().unwrap();
        let text = writer.finish().unwrap();
        assert_eq!(text, "{\"t\":21.5,\"n\":-9223372036854775808}");
        let mut reader = json::Reader::new(text);
        reader.next_event().unwrap();
        reader.next_event().unwrap();
        let Some(json::Event::Number(t)) = reader.next_event().unwrap() else { panic!() };
        assert_eq!(t.as_f64(), Ok(21.5));
    }

    fn options() {
        let args = ["-ab", "-o", "file", "rest"];
        let mut opts = getopt::GetOpt::new(&args, "abo:");
        assert_eq!(opts.next(), Some(getopt::Opt::Flag('a')));
        assert_eq!(opts.next(), Some(getopt::Opt::Flag('b')));
        assert_eq!(opts.next(), Some(getopt::Opt::Value('o', "file")));
        assert_eq!(opts.next(), None);
        assert_eq!(opts.operands(), ["rest"]);
    }
}

hermes::ktest_main!("libs");
