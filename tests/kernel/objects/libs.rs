//! The libraries that are plain code, on the real CPU. Their logic is tested on the host against models. What
//! can only be seen here is whether the word size, alignment and lack of atomics or hardware division
//! change anything, so it's one known answer each.
#![no_std]
#![no_main]

use hermes::{base64, cobs, getopt, hash, hash_map, hex, json, min_heap, rb, timeutil, utf8, uuid, winstream};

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
