//! CDC NCM against the virtual host, with NTB16s made here as Linux's `cdc_ncm` makes them, and ones made
//! wrong on purpose.

use super::*;
use crate::usb::request_type::{CLASS, IN as TO_HOST, INTERFACE as TO_INTERFACE};
use crate::usb::{Pipes, UsbError};
use crate::usbd::host::{DirectHost, VirtualHost};
use crate::usbd::{Device, Identity};

type Ncm = CdcNcm<2048, 2048, 8>;

const HOST_MAC: [u8; 6] = [0x02, 0x48, 0x45, 0x52, 0x00, 0x01];
const IN_EP: u8 = 0x82;
const OUT_EP: u8 = 0x01;

struct Bench {
    device: Device,
    ncm: Ncm,
    toggles: [u16; 2],
}

impl Bench {
    fn started() -> Self {
        let mut ncm = Ncm::new(HOST_MAC);
        let device = Device::new(Identity::zephyr(3, "NCM"), Speed::High, &mut [&mut ncm]).unwrap();
        let mut bench = Self {
            device,
            ncm,
            toggles: [0; 2],
        };
        bench.host(|host| {
            host.attach(3).unwrap();
            host.configure(1).unwrap();
            host.control_out(Setup::new(TO_INTERFACE, 11, 1, 1, 0), &[]).unwrap();
        });
        bench
    }

    fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut classes: [&mut dyn Class; 1] = [&mut self.ncm];
        let mut host = VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 3).with_toggles(self.toggles);
        let result = f(&mut host);
        self.toggles = host.toggles();
        result
    }

    fn send_block(&mut self, block: &[u8]) -> Result<(), UsbError> {
        self.host(|host| host.bulk_out(OUT_EP, block))
    }

    fn frames(&mut self) -> ([[u8; 1600]; 16], [usize; 16], usize) {
        let mut frames = [[0u8; 1600]; 16];
        let mut lengths = [0usize; 16];
        let mut count = 0;
        while let Some(length) = self.ncm.receive(&mut frames[count]) {
            lengths[count] = length;
            count += 1;
        }
        (frames, lengths, count)
    }
}

fn frame(length: usize, seed: u8) -> [u8; 1600] {
    let mut frame = [0u8; 1600];
    for (at, byte) in frame[..length].iter_mut().enumerate() {
        *byte = seed.wrapping_add(at as u8);
    }
    frame
}

/// An NTB16 as Linux makes one: the header, the table straight after it, then the datagrams, each on a
/// 4-byte boundary.
fn linux_block(frames: &[&[u8]], out: &mut [u8; 2048]) -> usize {
    out.fill(0);
    let table = NTH16_LENGTH;
    let table_length = 8 + 4 * (frames.len() + 1);
    let mut at = align(table + table_length);
    out[table..table + 4].copy_from_slice(&NDP16_SIGNATURE.to_le_bytes());
    out[table + 4..table + 6].copy_from_slice(&(table_length as u16).to_le_bytes());
    for (index, frame) in frames.iter().enumerate() {
        out[at..at + frame.len()].copy_from_slice(frame);
        let entry = table + 8 + 4 * index;
        out[entry..entry + 2].copy_from_slice(&(at as u16).to_le_bytes());
        out[entry + 2..entry + 4].copy_from_slice(&(frame.len() as u16).to_le_bytes());
        at = align(at + frame.len());
    }
    out[..4].copy_from_slice(&NTH16_SIGNATURE.to_le_bytes());
    out[4..6].copy_from_slice(&12u16.to_le_bytes());
    out[8..10].copy_from_slice(&(at as u16).to_le_bytes());
    out[10..12].copy_from_slice(&(table as u16).to_le_bytes());
    at
}

#[test]
fn the_parameters_are_what_cdc_ncm_reads() {
    let mut bench = Bench::started();
    let mut reply = [0u8; 28];
    let length = bench
        .host(|host| {
            host.control_in(
                Setup::new(TO_HOST | CLASS | TO_INTERFACE, GET_NTB_PARAMETERS, 0, 0, 28),
                &mut reply,
            )
        })
        .unwrap();
    assert_eq!(length, 28);
    assert_eq!(u16::from_le_bytes([reply[0], reply[1]]), 28);
    assert_eq!(u16::from_le_bytes([reply[2], reply[3]]), 1);
    assert_eq!(u32::from_le_bytes(reply[4..8].try_into().unwrap()), 2048);
    assert_eq!(u32::from_le_bytes(reply[16..20].try_into().unwrap()), 2048);
    assert_eq!(u16::from_le_bytes([reply[26], reply[27]]), 8);
    // Cut to what's asked for.
    let mut short = [0u8; 28];
    let length = bench
        .host(|host| {
            host.control_in(
                Setup::new(TO_HOST | CLASS | TO_INTERFACE, GET_NTB_PARAMETERS, 0, 0, 4),
                &mut short,
            )
        })
        .unwrap();
    assert_eq!(length, 4);
}

#[test]
fn the_input_size_is_taken_within_what_ncm_allows() {
    let mut bench = Bench::started();
    let set = |bench: &mut Bench, length: u16, data: &[u8]| {
        bench.host(|host| host.control_out(Setup::new(CLASS | TO_INTERFACE, SET_NTB_INPUT_SIZE, 0, 0, length), data))
    };
    // Below 2048 or above this side's own, refused.
    assert_eq!(set(&mut bench, 4, &1024u32.to_le_bytes()), Err(UsbError::Stall));
    assert_eq!(set(&mut bench, 4, &4096u32.to_le_bytes()), Err(UsbError::Stall));
    // The 8-byte form isn't offered.
    assert_eq!(set(&mut bench, 8, &[0, 8, 0, 0, 1, 0, 0, 0]), Err(UsbError::Stall));
    assert_eq!(bench.ncm.in_limit(), 2048);
    set(&mut bench, 4, &2048u32.to_le_bytes()).unwrap();
    let mut reply = [0u8; 4];
    bench
        .host(|host| {
            host.control_in(
                Setup::new(TO_HOST | CLASS | TO_INTERFACE, GET_NTB_INPUT_SIZE, 0, 0, 4),
                &mut reply,
            )
        })
        .unwrap();
    assert_eq!(u32::from_le_bytes(reply), 2048);
    // NTB16 only.
    assert_eq!(
        bench.host(|host| host.control_out(Setup::new(CLASS | TO_INTERFACE, SET_NTB_FORMAT, 1, 0, 0), &[])),
        Err(UsbError::Stall)
    );
    bench
        .host(|host| host.control_out(Setup::new(CLASS | TO_INTERFACE, SET_NTB_FORMAT, 0, 0, 0), &[]))
        .unwrap();
}

#[test]
fn several_datagrams_in_one_block_from_the_host() {
    let mut bench = Bench::started();
    let (a, b, c) = (frame(60, 1), frame(600, 2), frame(1000, 3));
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..60], &b[..600], &c[..1000]], &mut block);
    bench.send_block(&block[..length]).unwrap();
    let (frames, lengths, count) = bench.frames();
    assert_eq!(count, 3);
    assert_eq!(&lengths[..3], &[60, 600, 1000]);
    assert_eq!(&frames[1][..600], &b[..600]);
    assert_eq!(&frames[2][..1000], &c[..1000]);
    assert_eq!(bench.ncm.counts().multiple_received, 1);
}

#[test]
fn a_block_padded_to_the_most_ends_without_a_short_packet() {
    let mut bench = Bench::started();
    let a = frame(100, 9);
    let mut block = [0u8; 2048];
    linux_block(&[&a[..100]], &mut block);
    // Linux pads to dwNtbOutMaxSize, four whole packets, and sends nothing after.
    block[8..10].copy_from_slice(&2048u16.to_le_bytes());
    bench.send_block(&block).unwrap();
    let (frames, lengths, count) = bench.frames();
    assert_eq!((count, lengths[0]), (1, 100));
    assert_eq!(&frames[0][..100], &a[..100]);
}

#[test]
fn the_next_block_waits_until_this_one_is_read() {
    let mut bench = Bench::started();
    let a = frame(100, 1);
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..100]], &mut block);
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.send_block(&block[..length]), Err(UsbError::Timeout));
    let mut out = [0u8; 1600];
    assert_eq!(bench.ncm.receive(&mut out), Some(100));
    assert_eq!(bench.ncm.receive(&mut out), None);
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.ncm.receive(&mut out), Some(100));
}

/// Something done to a good block.
type Breakage = fn(&mut [u8; 2048]);

/// Each way a block can be wrong, and that a good one after it still comes through.
#[test]
fn a_block_that_is_no_good_is_dropped_whole() {
    let a = frame(100, 1);
    let mut good = [0u8; 2048];
    let length = linux_block(&[&a[..100]], &mut good);
    let breakages: [(&str, Breakage); 9] = [
        ("signature", |b| b[0] = b'X'),
        ("header length", |b| b[4] = 16),
        ("block longer than came", |b| {
            b[8..10].copy_from_slice(&2000u16.to_le_bytes())
        }),
        ("block shorter than a header", |b| {
            b[8..10].copy_from_slice(&8u16.to_le_bytes())
        }),
        ("table inside the header", |b| {
            b[10..12].copy_from_slice(&4u16.to_le_bytes())
        }),
        ("table not aligned", |b| b[10..12].copy_from_slice(&14u16.to_le_bytes())),
        ("table past the block", |b| {
            b[10..12].copy_from_slice(&0x7f0u16.to_le_bytes())
        }),
        ("table signature", |b| b[12] = b'X'),
        ("table length", |b| b[16..18].copy_from_slice(&12u16.to_le_bytes())),
    ];
    for (what, breakage) in breakages {
        let mut bench = Bench::started();
        let mut bad = good;
        breakage(&mut bad);
        bench.send_block(&bad[..length]).unwrap();
        let (_, _, count) = bench.frames();
        assert_eq!(count, 0, "{what}");
        assert_eq!(bench.ncm.counts().bad_blocks, 1, "{what}");
        bench.send_block(&good[..length]).unwrap();
        let (_, lengths, count) = bench.frames();
        assert_eq!((count, lengths[0]), (1, 100), "{what}");
    }
}

#[test]
fn a_whole_table_off_a_4_byte_boundary_is_no_good() {
    let mut bench = Bench::started();
    let a = frame(100, 1);
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..100]], &mut block);
    // The same table, whole and right in every other way, two bytes on.
    let table: [u8; 16] = block[12..28].try_into().unwrap();
    block[12..30].fill(0);
    block[14..30].copy_from_slice(&table);
    block[10..12].copy_from_slice(&14u16.to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.frames().2, 0);
    assert_eq!(bench.ncm.counts().bad_blocks, 1);
}

#[test]
fn a_datagram_outside_the_block_is_passed_over_and_the_rest_taken() {
    let mut bench = Bench::started();
    let (a, b) = (frame(100, 1), frame(200, 2));
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..100], &b[..200], &a[..100]], &mut block);
    // The second's length runs past the block's end; the first's index is inside the header.
    let entry = NTH16_LENGTH + 8 + 4;
    block[entry + 2..entry + 4].copy_from_slice(&(length as u16).to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    let (frames, lengths, count) = bench.frames();
    assert_eq!(count, 2);
    assert_eq!(&lengths[..2], &[100, 100]);
    assert_eq!(&frames[1][..100], &a[..100]);
    assert_eq!(bench.ncm.counts().bad_datagrams, 1);

    let mut bench = Bench::started();
    let length = linux_block(&[&a[..100], &b[..200]], &mut block);
    block[NTH16_LENGTH + 8..NTH16_LENGTH + 10].copy_from_slice(&4u16.to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    let (_, lengths, count) = bench.frames();
    assert_eq!((count, lengths[0]), (1, 200));
}

#[test]
fn a_table_without_its_zero_pair_ends_at_its_length() {
    let mut bench = Bench::started();
    let a = frame(100, 1);
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..100], &a[..100], &a[..100]], &mut block);
    // 12 is too short to be a table: dropped.
    block[NTH16_LENGTH + 4..NTH16_LENGTH + 6].copy_from_slice(&12u16.to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.frames().2, 0);
    // 16 has room for two pairs and no zero pair: the third isn't the table's.
    block[NTH16_LENGTH + 4..NTH16_LENGTH + 6].copy_from_slice(&16u16.to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.frames().2, 2);
}

#[test]
fn no_more_than_w_ntb_out_max_datagrams_are_taken() {
    let mut bench = Bench::started();
    let a = frame(60, 1);
    let frames: [&[u8]; 10] = [&a[..60]; 10];
    let mut block = [0u8; 2048];
    let length = linux_block(&frames, &mut block);
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.frames().2, 8);
}

#[test]
fn tables_that_chain_in_a_loop_end() {
    let mut bench = Bench::started();
    let a = frame(60, 1);
    let mut block = [0u8; 2048];
    let length = linux_block(&[&a[..60]], &mut block);
    // The table's next is itself.
    block[NTH16_LENGTH + 6..NTH16_LENGTH + 8].copy_from_slice(&(NTH16_LENGTH as u16).to_le_bytes());
    bench.send_block(&block[..length]).unwrap();
    assert_eq!(bench.frames().2, MAX_TABLES);
}

#[test]
fn frames_to_the_host_share_a_block_and_the_host_can_read_it() {
    let mut bench = Bench::started();
    let (a, b) = (frame(1000, 1), frame(500, 2));
    assert!(bench.ncm.send(&a[..1000]));
    assert!(bench.ncm.send(&b[..500]));
    // A third doesn't fit in 2048 with the others: it waits for the next block.
    assert!(!bench.ncm.send(&a[..1000]));
    let mut block = [0u8; 2048];
    let length = bench.host(|host| host.bulk_in(IN_EP, &mut block)).unwrap();
    let mut reader = Reader::new(&block[..length], 0).unwrap();
    assert_eq!(reader.next(&block), Some(Ok((12, 1000))));
    let (index, size) = reader.next(&block).unwrap().unwrap();
    assert_eq!((index % 4, size), (0, 500));
    assert_eq!(&block[index..index + 500], &b[..500]);
    assert_eq!(reader.next(&block), None);
    assert_eq!(bench.ncm.counts().multiple_sent, 1);
    // The next block's sequence number is the one after.
    assert!(bench.ncm.send(&a[..1000]));
    let length = bench.host(|host| host.bulk_in(IN_EP, &mut block)).unwrap();
    assert_eq!(u16::from_le_bytes([block[6], block[7]]), 1);
    assert!(Reader::new(&block[..length], 0).is_ok());
}

#[test]
fn a_block_of_whole_packets_ends_with_a_zero_length_one() {
    let mut bench = Bench::started();
    // 12 + 476 + a table of 16 = 504; with 8 more, 512, one whole packet.
    let a = frame(484, 1);
    assert!(bench.ncm.send(&a[..484]));
    let mut block = [0u8; 2048];
    assert_eq!(bench.host(|host| host.bulk_in(IN_EP, &mut block)), Ok(512));
    assert!(bench.ncm.send(&a[..100]));
    let length = bench.host(|host| host.bulk_in(IN_EP, &mut block)).unwrap();
    assert!(Reader::new(&block[..length], 0).is_ok());
}

#[test]
fn a_smaller_input_size_makes_smaller_blocks() {
    let mut ncm = CdcNcm::<2048, 4096, 8>::new(HOST_MAC);
    ncm.configured(true);
    ncm.set_alternate(1, 1);
    let a = frame(1400, 1);
    assert!(ncm.send(&a[..1400]));
    assert!(ncm.send(&a[..1400]));
    ncm.set_alternate(1, 1);
    let setup = Setup::new(CLASS | TO_INTERFACE, SET_NTB_INPUT_SIZE, 0, 0, 4);
    assert_eq!(ncm.control(&setup, &2048u32.to_le_bytes(), &mut []), Ok(0));
    assert_eq!(ncm.in_limit(), 2048);
    assert!(ncm.send(&a[..1400]));
    assert!(!ncm.send(&a[..1400]));
    // Setting 1 chosen again keeps it, as the host set it.
    ncm.set_alternate(1, 1);
    assert_eq!(ncm.in_limit(), 2048);
    // Setting 0 puts it back.
    ncm.set_alternate(1, 0);
    ncm.set_alternate(1, 1);
    assert_eq!(ncm.in_limit(), 4096);
}

#[test]
fn the_writer_s_blocks_are_read_back_whole() {
    let mut writer = Writer16::<2048>::new();
    let frames = [frame(61, 1), frame(1, 2), frame(999, 3)];
    let lengths = [61, 1, 999];
    for (frame, &length) in frames.iter().zip(&lengths) {
        assert!(writer.add(&frame[..length], 2048));
    }
    // What room says is left is what fits, and a byte more doesn't.
    let room = writer.room(2048);
    let mut probe = Writer16::<2048>::new();
    probe.bytes[..writer.end].copy_from_slice(&writer.bytes[..writer.end]);
    (probe.end, probe.count, probe.datagrams) = (writer.end, writer.count, writer.datagrams);
    assert!(probe.add(&[1; 1500][..room], 2048));
    assert!(!writer.add(&[1; 1500][..room + ALIGNMENT], 2048));
    let length = writer.finish(7);
    let bytes = &writer.bytes()[..length];
    let mut reader = Reader::new(bytes, 0).unwrap();
    for (frame, &length) in frames.iter().zip(&lengths) {
        let (index, size) = reader.next(bytes).unwrap().unwrap();
        assert_eq!(size, length);
        assert_eq!(&bytes[index..index + size], &frame[..length]);
    }
    assert_eq!(reader.next(bytes), None);
}
