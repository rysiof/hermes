extern crate std;

use super::rfc7541::EXAMPLES;
use super::*;
use std::vec::Vec;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

type Fields = Vec<(Vec<u8>, Vec<u8>)>;

fn decode<const N: usize>(decoder: &mut Decoder<N>, block: &[u8]) -> Result<Fields, HpackError> {
    let mut fields = Vec::new();
    let mut scratch = [0; 256];
    decoder.decode(block, &mut scratch, |name, value| {
        fields.push((name.to_vec(), value.to_vec()));
        Ok(())
    })?;
    Ok(fields)
}

fn table_of<const N: usize>(table: &DynamicTable<N>) -> Fields {
    (1..=table.len())
        .map(|index| {
            let (name, value) = table.get(index).unwrap();
            (name.to_vec(), value.to_vec())
        })
        .collect()
}

fn wanted(pairs: &[(&str, &str)]) -> Fields {
    pairs
        .iter()
        .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
        .collect()
}

/// C.1: 10 and 1337 with 5-bit prefixes, and 42 with 8.
#[test]
fn integers_as_appendix_c1_has_them() {
    for (value, prefix, bytes) in [(10, 5, &[0x0a][..]), (1337, 5, &[0x1f, 0x9a, 0x0a]), (42, 8, &[0x2a])] {
        let mut buffer = [0; 8];
        let mut out = Out::new(&mut buffer);
        encode_integer(&mut out, value, prefix, 0).unwrap();
        assert_eq!(out.written(), bytes);
        let mut at = 0;
        assert_eq!(decode_integer(bytes, &mut at, prefix), Ok(value));
        assert_eq!(at, bytes.len());
    }
    // Past 32 bits, or more continuation bytes than that could need, or ending in the middle.
    let mut at = 0;
    assert_eq!(
        decode_integer(&[0x1f, 0xff, 0xff, 0xff, 0xff, 0x7f], &mut at, 5),
        Err(HpackError::Overflow)
    );
    let mut at = 0;
    assert_eq!(
        decode_integer(&[0x1f, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], &mut at, 5),
        Err(HpackError::Overflow)
    );
    let mut at = 0;
    assert_eq!(decode_integer(&[0x1f, 0x9a], &mut at, 5), Err(HpackError::Truncated));
    let mut at = 0;
    assert_eq!(
        decode_integer(&[0x1f, 0xe0, 0xff, 0xff, 0xff, 0x0f], &mut at, 5),
        Ok(u32::MAX)
    );
}

/// Every example of C.2 to C.6, decoded, each section's on one decoder, with the table after each as the
/// RFC has it; then encoded by an encoder as the RFC's would, which has to give the same bytes.
#[test]
fn appendix_c_decoded_and_encoded() {
    let mut decoders: (Decoder<4096>, Decoder<256>) = (Decoder::new(), Decoder::new());
    let mut encoders: (Encoder<4096>, Encoder<256>) = (Encoder::new(false), Encoder::new(false));
    let mut section = "";
    for example in &EXAMPLES {
        let group = &example.section[..3];
        // C.2's examples each start afresh; the others go on from the one before.
        if group != section || group == "C.2" {
            section = group;
            let huffman = matches!(group, "C.4" | "C.6");
            decoders = (Decoder::new(), Decoder::new());
            encoders = (Encoder::new(huffman), Encoder::new(huffman));
        }
        let block = hex(example.encoded);
        // C.5 and C.6 have a table of 256 bytes.
        let small = matches!(group, "C.5" | "C.6");
        let (fields, table, size) = if small {
            let fields = decode(&mut decoders.1, &block).unwrap();
            (fields, table_of(decoders.1.table()), decoders.1.table().size())
        } else {
            let fields = decode(&mut decoders.0, &block).unwrap();
            (fields, table_of(decoders.0.table()), decoders.0.table().size())
        };
        assert_eq!(fields, wanted(example.fields), "{}", example.section);
        assert_eq!(table, wanted(example.table), "{}", example.section);
        assert_eq!(size, example.table_size, "{}", example.section);

        let indexing = match example.section {
            "C.2.2" => Indexing::Without,
            "C.2.3" => Indexing::Never,
            _ => Indexing::Incremental,
        };
        let pairs: Vec<(&[u8], &[u8], Indexing)> = example
            .fields
            .iter()
            .map(|(name, value)| (name.as_bytes(), value.as_bytes(), indexing))
            .collect();
        let mut buffer = [0; 512];
        let mut out = Out::new(&mut buffer);
        if small {
            encoders.1.encode(pairs, &mut out).unwrap();
        } else {
            encoders.0.encode(pairs, &mut out).unwrap();
        }
        assert_eq!(out.written(), &block[..], "{}", example.section);
    }
}

#[test]
fn huffman_both_ways_for_every_byte() {
    let all: Vec<u8> = (0..=255).collect();
    let mut buffer = [0; 1024];
    let mut out = Out::new(&mut buffer);
    huffman_encode(&all, &mut out).unwrap();
    assert_eq!(out.len(), huffman_length(&all));
    let mut back = [0; 256];
    assert_eq!(huffman_decode(out.written(), &mut back), Ok(256));
    assert_eq!(&back[..], &all[..]);
}

/// §5.2: EOS in a string, padding of 8 bits or more, padding that isn't ones.
#[test]
fn huffman_refuses_eos_and_bad_padding() {
    let mut out = [0; 16];
    // EOS, 30 ones, then padding.
    assert_eq!(
        huffman_decode(&[0xff, 0xff, 0xff, 0xff], &mut out),
        Err(HpackError::BadHuffman)
    );
    // "0" is 00000, then 11 of padding would be fine; a whole byte of ones more is not.
    assert_eq!(huffman_decode(&[0x07], &mut out), Ok(1));
    assert_eq!(huffman_decode(&[0x07, 0xff], &mut out), Err(HpackError::BadHuffman));
    // Padding of zeros.
    assert_eq!(huffman_decode(&[0x00], &mut out), Err(HpackError::BadHuffman));
    // Too long for where it's going.
    assert_eq!(huffman_decode(&[0x00, 0x07], &mut out[..1]), Err(HpackError::TooLong));
}

#[test]
fn indexes_past_both_tables_are_refused() {
    let mut decoder: Decoder<4096> = Decoder::new();
    assert_eq!(decode(&mut decoder, &[0x80]), Err(HpackError::BadIndex));
    assert_eq!(
        decode(&mut decoder, &[0xbd]).unwrap(),
        wanted(&[("www-authenticate", "")])
    );
    assert_eq!(decode(&mut decoder, &[0xbe]), Err(HpackError::BadIndex));
    // A name by an index past them.
    assert_eq!(decode(&mut decoder, &[0x7e, 0x01, b'x']), Err(HpackError::BadIndex));
    // One entry in the dynamic table: 62 is it, 63 isn't.
    decode(
        &mut decoder,
        &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572"),
    )
    .unwrap();
    assert_eq!(
        decode(&mut decoder, &[0xbe]).unwrap(),
        wanted(&[("custom-key", "custom-header")])
    );
    assert_eq!(decode(&mut decoder, &[0xbf]), Err(HpackError::BadIndex));
}

/// §4.2 and §6.3: an update only at a block's start, never past what this end allowed; and the table evicts to
/// fit what it's told.
#[test]
fn table_size_updates_are_bounded() {
    let mut decoder: Decoder<4096> = Decoder::new();
    decoder.allow(100);
    // 101 is past what was allowed.
    assert_eq!(decode(&mut decoder, &[0x3f, 0x46]), Err(HpackError::BadTableSize));
    assert_eq!(decode(&mut decoder, &[0x3f, 0x45]), Ok(Vec::new()));
    assert_eq!(decoder.table().max_size(), 100);
    // After a field, not allowed.
    assert_eq!(decode(&mut decoder, &[0x82, 0x20]), Err(HpackError::BadTableSize));
    // Two entries of 55 don't fit in 100: the older goes.
    decode(
        &mut decoder,
        &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572"),
    )
    .unwrap();
    decode(
        &mut decoder,
        &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646573"),
    )
    .unwrap();
    assert_eq!(table_of(decoder.table()), wanted(&[("custom-key", "custom-heades")]));
    assert_eq!(decoder.table().size(), 55);
    // An entry bigger than the whole table empties it.
    let mut big = vec_of(&[0x40, 0x01, b'x', 0x7f, 0x00]);
    big.extend(core::iter::repeat_n(b'y', 127));
    decode(&mut decoder, &big).unwrap();
    assert!(decoder.table().is_empty());
    // Size 0 empties it too.
    decode(
        &mut decoder,
        &hex("400a637573746f6d2d6b65790d637573746f6d2d686561646572"),
    )
    .unwrap();
    assert_eq!(decode(&mut decoder, &[0x20]), Ok(Vec::new()));
    assert!(decoder.table().is_empty());
}

fn vec_of(bytes: &[u8]) -> Vec<u8> {
    bytes.to_vec()
}

/// The encoder says the peer's smaller table first, then shrinks its own as the decoder will.
#[test]
fn the_encoder_follows_the_peers_table_size() {
    let mut encoder: Encoder<4096> = Encoder::new(true);
    let mut decoder: Decoder<4096> = Decoder::new();
    for round in 0..3 {
        if round == 1 {
            encoder.peer_allows(0);
            encoder.peer_allows(64);
            decoder.allow(64);
        }
        let fields: [(&[u8], &[u8], Indexing); 3] = [
            (b":status", b"200", Indexing::Incremental),
            (
                b"x-long-header-name",
                b"a value long enough to need most of the room",
                Indexing::Incremental,
            ),
            (b"set-cookie", b"secret", Indexing::Never),
        ];
        let mut buffer = [0; 256];
        let mut out = Out::new(&mut buffer);
        encoder.encode(fields, &mut out).unwrap();
        if round == 1 {
            // 0 then 64, at the start.
            assert_eq!(&out.written()[..3], &[0x20, 0x3f, 0x21]);
        }
        let got = decode(&mut decoder, out.written()).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].1, b"a value long enough to need most of the room");
        assert_eq!(table_of(encoder.table()), table_of(decoder.table()));
        assert!(decoder.table().size() <= decoder.table().max_size());
    }
}
