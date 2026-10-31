// Two network interfaces joined by QEMU's hub, so a frame sent on one really goes through QEMU's
// network layer and arrives at the other, with no host network involved.

use hermes_drivers::ethernet::{self, Ethernet, EthernetError};
use hermes_drivers::virtio::claims;

const MAC_A: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x01];
const MAC_B: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x02];
const MAX: usize = 1514;
/// How many times to look for a frame before deciding it isn't coming.
const LOOKS: u32 = 50_000_000;

fn interface(label: &str) -> &'static dyn Ethernet {
    ethernet::of(hermes::device::get(label).unwrap()).unwrap()
}

/// Whichever way round QEMU put them.
fn pair() -> (&'static dyn Ethernet, &'static dyn Ethernet) {
    (interface("eth0"), interface("eth1"))
}

/// Makes a frame with real addresses in it, whose content depends on all of its arguments, so that
/// neither an old frame nor one from the other interface passes for this one.
fn frame(from: &dyn Ethernet, to: &dyn Ethernet, seed: u32, length: usize, out: &mut [u8]) {
    out[..6].copy_from_slice(&to.mac_address());
    out[6..12].copy_from_slice(&from.mac_address());
    out[12..14].copy_from_slice(&[0x88, 0xb5]);
    let mut state = seed.wrapping_mul(2_654_435_761) | 1;
    for byte in &mut out[14..length] {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }
}

fn wait_for_frame(on: &dyn Ethernet, buffer: &mut [u8]) -> usize {
    for _ in 0..LOOKS {
        if let Some(length) = on.receive(buffer).unwrap() {
            return length;
        }
    }
    panic!("no frame arrived");
}

fn send_retrying(on: &dyn Ethernet, data: &[u8]) {
    for _ in 0..LOOKS {
        match on.send(data) {
            Ok(()) => return,
            Err(EthernetError::Busy) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    panic!("the device never took the frame");
}

/// Sends a frame one way and checks that exactly it came out the other end.
fn across(from: &dyn Ethernet, to: &dyn Ethernet, seed: u32, length: usize) {
    let mut sent = [0; MAX];
    frame(from, to, seed, length, &mut sent);
    send_retrying(from, &sent[..length]);
    let mut got = [0; MAX];
    let arrived = wait_for_frame(to, &mut got);
    assert_eq!(arrived, length);
    assert_eq!(got[..length], sent[..length]);
}

/// Leaves nothing in the way, whatever ran before.
fn drain() {
    let (a, b) = pair();
    let mut buffer = [0; MAX];
    for _ in 0..3 {
        while a.receive(&mut buffer).unwrap().is_some() {}
        while b.receive(&mut buffer).unwrap().is_some() {}
    }
}

hermes::ktest! {
    fn both_are_on_the_transport_this_test_asked_for() {
        assert!(hermes::device::get("eth0").unwrap().is_ready());
        assert!(hermes::device::get("eth1").unwrap().is_ready());
        assert_eq!(claims(), EXPECTED_CLAIMS);
    }

    fn their_addresses_are_the_ones_on_the_command_line() {
        let (a, b) = pair();
        let (a, b) = (a.mac_address(), b.mac_address());
        assert_ne!(a, b);
        assert!(a == MAC_A || a == MAC_B, "{a:?}");
        assert!(b == MAC_A || b == MAC_B, "{b:?}");
    }

    fn the_link_is_up() {
        let (a, b) = pair();
        assert!(a.link_up());
        assert!(b.link_up());
    }

    fn a_frame_goes_across_and_arrives_whole() {
        drain();
        let (a, b) = pair();
        across(a, b, 1, 200);
    }

    fn a_frame_goes_back_the_other_way() {
        drain();
        let (a, b) = pair();
        across(b, a, 2, 200);
    }

    fn the_largest_and_smallest_arrive_whole() {
        drain();
        let (a, b) = pair();
        across(a, b, 3, MAX);
        across(b, a, 4, MAX);
        across(a, b, 5, 64);
        across(b, a, 6, 64);
        // No payload at all, which real Ethernet would need padding for. Padding is the caller's.
        across(a, b, 10, 14);
    }

    fn the_sender_doesnt_hear_itself() {
        drain();
        let (a, b) = pair();
        across(a, b, 7, 100);
        let mut buffer = [0; MAX];
        for _ in 0..100_000 {
            assert_eq!(a.receive(&mut buffer), Ok(None));
        }
    }

    fn nothing_arrives_when_nothing_was_sent() {
        drain();
        let (a, _) = pair();
        assert_eq!(a.receive(&mut [0; MAX]), Ok(None));
    }

    fn lengths_ethernet_doesnt_have_are_refused() {
        let (a, _) = pair();
        assert_eq!(a.send(&[0; 13]), Err(EthernetError::BadLength));
        assert_eq!(a.send(&[0; MAX + 1]), Err(EthernetError::BadLength));
    }

    fn a_buffer_too_small_loses_only_that_frame() {
        drain();
        let (a, b) = pair();
        let mut data = [0; 300];
        frame(a, b, 8, 300, &mut data);
        send_retrying(a, &data);
        let mut small = [0; 100];
        let mut outcome = Ok(None);
        for _ in 0..LOOKS {
            outcome = b.receive(&mut small);
            if outcome != Ok(None) {
                break;
            }
        }
        assert_eq!(outcome, Err(EthernetError::TooSmall));
        across(a, b, 9, 300);
    }

    fn many_more_frames_than_buffers_all_arrive_in_order() {
        drain();
        let (a, b) = pair();
        for seed in 100..400 {
            across(a, b, seed, 60 + (seed as usize * 37) % 1400);
        }
    }

    fn several_can_wait_for_their_turn() {
        drain();
        let (a, b) = pair();
        for round in 0..30u32 {
            let mut sent = [[0u8; 128]; 4];
            for (index, data) in sent.iter_mut().enumerate() {
                frame(a, b, round * 10 + index as u32, 128, data);
                send_retrying(a, data);
            }
            for data in &sent {
                let mut got = [0; MAX];
                assert_eq!(wait_for_frame(b, &mut got), 128);
                assert_eq!(got[..128], data[..]);
            }
        }
    }
}

hermes::ktest_main!("virtio_net");
