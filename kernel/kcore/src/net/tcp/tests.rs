//! A connection against scripted segments, then two against each other over a network that loses,
//! repeats and reorders what it's given, with the bytes that come out checked against what went in.

use super::*;
use crate::testutil::Rng;
use std::boxed::Box;
use std::vec;
use std::vec::Vec;

const MSS: u16 = 1000;
type Small = Tcb<4096, 4096>;

fn tcb() -> Box<Small> {
    Box::new(Small::new())
}

fn seg<'a>(seq: u32, ack: u32, flags: u8, window: u16, payload: &'a [u8]) -> Tcp<'a> {
    Tcp {
        src_port: 1,
        dst_port: 2,
        seq,
        ack,
        flags,
        window,
        mss: None,
        payload,
    }
}

fn send_next(t: &mut Small, now: u64) -> Option<Segment> {
    t.tick(now);
    let segment = t.next_segment()?;
    t.segment_sent(&segment, now);
    Some(segment)
}

/// Up to the point where data can flow, as the one that connected. Our ISS is 100 and theirs 5000, so
/// our first byte is 101 and theirs 5001.
fn connected() -> Box<Small> {
    let mut t = tcb();
    t.connect(100, MSS);
    let syn = send_next(&mut t, 0).unwrap();
    assert_eq!(syn.flags, TCP_SYN);
    assert_eq!(syn.seq, 100);
    assert_eq!(syn.mss, Some(MSS));
    let mut synack = seg(5000, 101, TCP_SYN | TCP_ACK, 4096, &[]);
    synack.mss = Some(MSS);
    assert_eq!(t.on_segment(&synack, 1), None);
    assert_eq!(t.state(), State::Established);
    let ack = send_next(&mut t, 1).unwrap();
    assert_eq!((ack.seq, ack.ack, ack.flags), (101, 5001, TCP_ACK));
    t
}

/// The same as the one that was connected to.
fn accepted() -> Box<Small> {
    let mut t = tcb();
    let mut syn = seg(5000, 0, TCP_SYN, 4096, &[]);
    syn.mss = Some(MSS);
    t.accept_syn(&syn, 100, MSS, DEFAULT_MSS_V4, 0);
    assert_eq!(t.state(), State::SynReceived);
    let synack = send_next(&mut t, 0).unwrap();
    assert_eq!(synack.flags, TCP_SYN | TCP_ACK);
    assert_eq!((synack.seq, synack.ack), (100, 5001));
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[]), 1), None);
    assert_eq!(t.state(), State::Established);
    t
}

#[test]
fn sequence_comparisons_work_across_the_wrap() {
    assert!(seq_lt(1, 2));
    assert!(seq_lt(u32::MAX, 0));
    assert!(seq_lt(0xffff_fff0, 0x10));
    assert!(!seq_lt(0x10, 0xffff_fff0));
    assert!(seq_le(5, 5));
}

#[test]
fn three_way_handshakes_both_ways() {
    let t = connected();
    assert!(t.writable());
    assert!(!t.readable());
    let t = accepted();
    assert!(t.writable());
}

#[test]
fn a_reset_to_connecting_is_refused() {
    let mut t = tcb();
    t.connect(100, MSS);
    send_next(&mut t, 0);
    assert_eq!(t.on_segment(&seg(0, 101, TCP_RST | TCP_ACK, 0, &[]), 1), None);
    assert_eq!(t.state(), State::Closed);
    assert_eq!(t.error(), Some(TcpError::Refused));
    assert_eq!(t.recv(&mut [0; 4]), Err(TcpError::Refused));
    assert_eq!(t.send(&[1]), Err(TcpError::Refused));
}

#[test]
fn a_reset_with_the_wrong_ack_doesnt_stop_connecting() {
    let mut t = tcb();
    t.connect(100, MSS);
    send_next(&mut t, 0);
    assert_eq!(t.on_segment(&seg(0, 999, TCP_RST | TCP_ACK, 0, &[]), 1), None);
    assert_eq!(t.state(), State::SynSent);
    // A reset with no ACK can't say which connection it's about.
    assert_eq!(t.on_segment(&seg(0, 0, TCP_RST, 0, &[]), 1), None);
    assert_eq!(t.state(), State::SynSent);
}

#[test]
fn a_syn_ack_for_something_else_gets_a_reset() {
    let mut t = tcb();
    t.connect(100, MSS);
    send_next(&mut t, 0);
    assert_eq!(
        t.on_segment(&seg(5000, 999, TCP_SYN | TCP_ACK, 4096, &[]), 1),
        Some(Reset { seq: 999, ack: None })
    );
    assert_eq!(t.state(), State::SynSent);
}

#[test]
fn both_ends_connecting_at_once_meet_in_the_middle() {
    let mut t = tcb();
    t.connect(100, MSS);
    send_next(&mut t, 0);
    assert_eq!(t.on_segment(&seg(5000, 0, TCP_SYN, 4096, &[]), 1), None);
    assert_eq!(t.state(), State::SynReceived);
    let synack = send_next(&mut t, 1).unwrap();
    assert_eq!(synack.flags, TCP_SYN | TCP_ACK);
    assert_eq!((synack.seq, synack.ack), (100, 5001));
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[]), 2), None);
    assert_eq!(t.state(), State::Established);
}

#[test]
fn a_syn_is_sent_again_until_its_time_runs_out() {
    let mut t = tcb();
    t.connect(100, MSS);
    send_next(&mut t, 0);
    let mut now = 0;
    let mut seen = 1;
    while t.state() == State::SynSent {
        now += 100;
        assert!(now < 200_000, "it never gave up");
        if let Some(segment) = send_next(&mut t, now) {
            assert_eq!(segment.seq, 100);
            assert_eq!(segment.flags, TCP_SYN);
            seen += 1;
        }
    }
    assert_eq!(seen, 1 + usize::from(MAX_SYN_RETRIES));
    assert_eq!(t.error(), Some(TcpError::TimedOut));
    // 1, 2, 4, 8, 16 and 32 seconds, with its answer waited for after the last.
    assert!((63_000..65_000).contains(&now), "{now}");
}

#[test]
fn a_half_open_connection_gives_up_sooner() {
    let mut t = tcb();
    t.accept_syn(&seg(5000, 0, TCP_SYN, 4096, &[]), 100, MSS, DEFAULT_MSS_V4, 0);
    send_next(&mut t, 0);
    let mut now = 0;
    while t.state() == State::SynReceived {
        now += 100;
        assert!(now < 60_000, "it never gave up");
        send_next(&mut t, now);
    }
    assert!(now <= 16_000, "{now}");
}

#[test]
fn a_repeated_syn_gets_the_syn_ack_again() {
    let mut t = tcb();
    t.accept_syn(&seg(5000, 0, TCP_SYN, 4096, &[]), 100, MSS, DEFAULT_MSS_V4, 0);
    send_next(&mut t, 0);
    assert_eq!(t.next_segment(), None);
    assert_eq!(t.on_segment(&seg(5000, 0, TCP_SYN, 4096, &[]), 1), None);
    let again = send_next(&mut t, 1).unwrap();
    assert_eq!(again.flags, TCP_SYN | TCP_ACK);
    assert_eq!(again.seq, 100);
}

#[test]
fn the_wrong_ack_to_a_syn_ack_gets_a_reset() {
    let mut t = tcb();
    t.accept_syn(&seg(5000, 0, TCP_SYN, 4096, &[]), 100, MSS, DEFAULT_MSS_V4, 0);
    send_next(&mut t, 0);
    assert_eq!(
        t.on_segment(&seg(5001, 999, TCP_ACK, 4096, &[]), 1),
        Some(Reset { seq: 999, ack: None })
    );
    assert_eq!(t.state(), State::SynReceived);
}

#[test]
fn a_tiny_mss_is_raised_and_a_huge_one_is_lowered() {
    for (asked, got) in [(0, MIN_PEER_MSS), (1, MIN_PEER_MSS), (u16::MAX, MSS)] {
        let mut t = tcb();
        let mut syn = seg(5000, 0, TCP_SYN, 4096, &[]);
        syn.mss = Some(asked);
        t.accept_syn(&syn, 100, MSS, DEFAULT_MSS_V4, 0);
        assert_eq!(t.mss, got, "{asked}");
    }
    let mut t = tcb();
    t.accept_syn(&seg(5000, 0, TCP_SYN, 4096, &[]), 100, MSS, 536, 0);
    assert_eq!(t.mss, 536, "with no option it's the RFC's default");
}

#[test]
fn data_goes_out_in_segments_within_the_window() {
    let mut t = connected();
    t.snd_wnd = 2500;
    assert_eq!(t.send(&[7; 4096]), Ok(4096));
    let first = send_next(&mut t, 2).unwrap();
    assert_eq!((first.seq, first.data_len), (101, usize::from(MSS)));
    let second = send_next(&mut t, 2).unwrap();
    assert_eq!((second.seq, second.data_len), (1101, usize::from(MSS)));
    // Half a segment's room, with data in flight: wait for more, rather than dribble.
    assert_eq!(send_next(&mut t, 2), None);
    assert_eq!(t.on_segment(&seg(5001, 2101, TCP_ACK, 2500, &[]), 3), None);
    assert_eq!(t.unacknowledged(), 2096);
}

#[test]
fn a_short_write_waits_for_data_in_flight_unless_told_not_to() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 10]), Ok(10));
    assert_eq!(send_next(&mut t, 2).unwrap().data_len, 10);
    assert_eq!(t.send(&[2; 10]), Ok(10));
    assert_eq!(send_next(&mut t, 2), None);
    t.set_nodelay(true);
    let second = send_next(&mut t, 2).unwrap();
    assert_eq!((second.seq, second.data_len), (111, 10));
    assert_ne!(second.flags & TCP_PSH, 0);
}

#[test]
fn write_data_gives_what_was_written_even_across_the_buffers_end() {
    let mut t = connected();
    assert_eq!(t.send(&[0xaa; 4000]), Ok(4000));
    t.snd_wnd = 8000;
    t.cwnd = 8000;
    while let Some(segment) = send_next(&mut t, 2) {
        let end = segment.seq.wrapping_add(segment.data_len as u32);
        assert_eq!(t.on_segment(&seg(5001, end, TCP_ACK, 4096, &[]), 3), None);
    }
    let data: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
    assert_eq!(t.send(&data), Ok(3000));
    let mut got = Vec::new();
    while let Some(segment) = send_next(&mut t, 4) {
        let mut out = vec![0; segment.data_len];
        t.write_data(&segment, &mut out);
        got.extend_from_slice(&out);
    }
    assert_eq!(got, data);
}

#[test]
fn a_full_buffer_says_so_and_room_comes_back_with_acknowledgments() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 5000]), Ok(4096));
    assert!(!t.writable());
    assert_eq!(t.send(&[1; 10]), Err(TcpError::WouldBlock));
    send_next(&mut t, 2).unwrap();
    assert_eq!(t.on_segment(&seg(5001, 1101, TCP_ACK, 4096, &[]), 3), None);
    assert!(t.writable());
    assert_eq!(t.send(&[1; 2000]), Ok(1000));
}

#[test]
fn data_coming_in_can_be_read() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"hello"), 2), None);
    assert!(t.readable());
    let mut out = [0; 10];
    assert_eq!(t.recv(&mut out), Ok(5));
    assert_eq!(&out[..5], b"hello");
    assert!(!t.readable());
    assert_eq!(t.recv(&mut out), Err(TcpError::WouldBlock));
}

#[test]
fn a_lone_segment_gets_its_ack_late_and_two_get_it_at_once() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[1; 100]), 2), None);
    assert_eq!(t.next_segment(), None);
    assert_eq!(send_next(&mut t, 2 + DELAYED_ACK_MS - 1), None);
    let ack = send_next(&mut t, 2 + DELAYED_ACK_MS).unwrap();
    assert_eq!(ack.ack, 5101);
    assert_eq!(t.recv(&mut [0; 200]), Ok(100));
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[1; 1000]), 2), None);
    assert_eq!(t.next_segment(), None);
    assert_eq!(t.on_segment(&seg(6001, 101, TCP_ACK, 4096, &[1; 1000]), 2), None);
    assert_eq!(t.next_segment().unwrap().ack, 7001);
}

#[test]
fn out_of_order_data_is_kept_and_acked_at_once_for_what_is_missing() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5006, 101, TCP_ACK, 4096, b"world"), 2), None);
    assert!(!t.readable(), "there's a gap before it");
    let ack = send_next(&mut t, 2).unwrap();
    assert_eq!(ack.ack, 5001);
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"hello"), 2), None);
    let mut out = [0; 20];
    assert_eq!(t.recv(&mut out), Ok(10));
    assert_eq!(&out[..10], b"helloworld");
    assert_eq!(send_next(&mut t, 2).unwrap().ack, 5011);
}

#[test]
fn the_next_byte_is_taken_however_many_gaps_there_are_ahead_of_it() {
    let mut t = connected();
    // More separate pieces ahead than it keeps track of, and none touching what's to come next, as
    // one that did would merge with it and need no room of its own.
    for piece in 0..2 * MAX_OUT_OF_ORDER as u32 {
        assert_eq!(
            t.on_segment(&seg(5021 + 20 * piece, 101, TCP_ACK, 4096, &[7; 10]), 2),
            None
        );
    }
    assert_eq!(t.rx.ahead_count, MAX_OUT_OF_ORDER);
    assert!(!t.readable());
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[1; 10]), 3), None);
    let mut out = [0; 32];
    assert_eq!(t.recv(&mut out), Ok(10));
    assert_eq!(out[..10], [1; 10]);
}

#[test]
fn data_outside_the_window_doesnt_go_in_and_gets_an_ack() {
    let mut t = connected();
    for seq in [5001 + 4096, 5001 + 100_000, 4000, 5001u32.wrapping_sub(0x8000_0000)] {
        assert_eq!(t.on_segment(&seg(seq, 101, TCP_ACK, 4096, b"evil"), 2), None);
        assert!(!t.readable(), "{seq}");
        assert_eq!(send_next(&mut t, 2).unwrap().ack, 5001, "{seq}");
    }
}

#[test]
fn what_runs_past_the_window_is_cut_off() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[9; 5000]), 2), None);
    let mut out = vec![0; 6000];
    assert_eq!(t.recv(&mut out), Ok(4096));
    assert_eq!(send_next(&mut t, 2).unwrap().ack, 5001 + 4096);
}

#[test]
fn data_already_had_is_cut_off_the_front() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"hello"), 2), None);
    assert_eq!(t.on_segment(&seg(5003, 101, TCP_ACK, 4096, b"llo world"), 2), None);
    let mut out = [0; 20];
    assert_eq!(t.recv(&mut out), Ok(11));
    assert_eq!(&out[..11], b"hello world");
}

#[test]
fn a_full_receive_buffer_closes_the_window_and_reading_reopens_it() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[1; 4096]), 2), None);
    let closed = send_next(&mut t, 2).unwrap();
    assert_eq!(closed.window, 0);
    // A probe gets the same answer, and its byte doesn't go in.
    assert_eq!(t.on_segment(&seg(5001 + 4096, 101, TCP_ACK, 4096, &[2]), 3), None);
    let answer = send_next(&mut t, 3).unwrap();
    assert_eq!((answer.ack, answer.window), (5001 + 4096, 0));
    assert_eq!(t.recv(&mut [0; 4096]), Ok(4096));
    let open = send_next(&mut t, 4).expect("the far end needs to hear the window's open");
    assert_eq!(open.window, 4096);
}

#[test]
fn a_zero_window_is_probed_until_it_opens() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 0, &[]), 2), None);
    assert_eq!(t.send(&[1, 2, 3]), Ok(3));
    assert_eq!(send_next(&mut t, 2), None);
    let mut now = 2;
    let mut probes = 0;
    while probes < 3 {
        now += 50;
        assert!(now < 100_000);
        if let Some(segment) = send_next(&mut t, now) {
            assert_eq!((segment.seq, segment.data_len), (101, 1));
            assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 0, &[]), now), None);
            probes += 1;
        }
    }
    assert_eq!(t.state(), State::Established, "a closed window isn't a dead connection");
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, &[]), now), None);
    let segment = send_next(&mut t, now).unwrap();
    assert_eq!((segment.seq, segment.data_len), (101, 3));
}

#[test]
fn a_window_shutting_with_data_in_flight_doesnt_lose_the_connection() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 1000]), Ok(1000));
    send_next(&mut t, 2).unwrap();
    // The ACK for something else, with the window now shut, and what's in flight lost.
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 0, b"x"), 3), None);
    let mut now = 3;
    let mut probes = 0;
    while now < 600_000 {
        now += 100;
        if let Some(segment) = send_next(&mut t, now)
            && segment.data_len > 0
        {
            assert_eq!(segment.seq, 101);
            assert_eq!(segment.data_len, 1, "it's only allowed to ask");
            probes += 1;
            assert_eq!(t.on_segment(&seg(5002, 101, TCP_ACK, 0, &[]), now), None);
        }
    }
    assert!(probes > 3, "{probes}");
    assert_eq!(t.state(), State::Established);
    // It opens, and what was lost goes again.
    assert_eq!(t.on_segment(&seg(5002, 101, TCP_ACK, 4096, &[]), now), None);
    let segment = send_next(&mut t, now).unwrap();
    assert_eq!((segment.seq, segment.data_len), (101, 1000));
}

#[test]
fn a_probe_taken_up_counts_as_sent() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 0, &[]), 2), None);
    assert_eq!(t.send(&[1, 2, 3]), Ok(3));
    let mut now = 2;
    let probe = loop {
        now += 50;
        assert!(now < 10_000);
        if let Some(segment) = send_next(&mut t, now) {
            break segment;
        }
    };
    assert_eq!(probe.data_len, 1);
    // It had room after all, by then.
    assert_eq!(t.on_segment(&seg(5001, 102, TCP_ACK, 4096, &[]), now), None);
    assert_eq!(t.unacknowledged(), 2);
    let rest = send_next(&mut t, now).unwrap();
    assert_eq!((rest.seq, rest.data_len), (102, 2));
}

#[test]
fn a_timeout_sends_again_from_the_oldest_and_backs_off() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 2000]), Ok(2000));
    let first = send_next(&mut t, 10).unwrap();
    let second = send_next(&mut t, 10).unwrap();
    assert_eq!(second.seq, first.seq + 1000);
    assert_eq!(send_next(&mut t, 10), None);
    let rto = t.rto;
    assert_eq!(send_next(&mut t, 10 + rto - 1), None);
    let again = send_next(&mut t, 10 + rto).unwrap();
    assert_eq!(again.seq, first.seq);
    assert_eq!(t.rto, rto * 2);
    assert_eq!(t.cwnd, u32::from(MSS), "back to one segment at a time");
    assert_eq!(send_next(&mut t, 10 + rto), None);
    // An ACK for what's been sent, before it went again, is still fine.
    assert_eq!(
        t.on_segment(&seg(5001, second.seq + 1000, TCP_ACK, 4096, &[]), 10 + rto + 1),
        None
    );
    assert_eq!(t.unacknowledged(), 0);
}

#[test]
fn an_ack_after_going_back_still_says_how_far_it_had_got() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 2000]), Ok(2000));
    let sent = send_next(&mut t, 2).unwrap();
    send_next(&mut t, 2).unwrap();
    let rto = t.rto;
    // Only one goes back out, as it's starting again from one segment at a time.
    assert_eq!(send_next(&mut t, 2 + rto).unwrap().seq, sent.seq);
    assert_eq!(t.next_segment(), None);
    // The far end's own retransmission gets an ACK. With the sequence number from before where the
    // far end is, it wouldn't be looked at, and if both ends do so the connection is over.
    assert_eq!(t.on_segment(&seg(5000, 101, TCP_ACK, 4096, b"x"), 2 + rto), None);
    t.rto_deadline = Some(u64::MAX);
    let ack = t.next_segment().unwrap();
    assert_eq!(ack.flags, TCP_ACK);
    assert_eq!(ack.seq, sent.seq + 2000);
}

#[test]
fn giving_up_on_data_comes_after_all_its_retries() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 100]), Ok(100));
    let mut now = 2;
    let mut sends = 0;
    while t.state() == State::Established {
        if send_next(&mut t, now).is_some() {
            sends += 1;
        }
        now += 50;
        assert!(now < 1_000_000);
    }
    assert_eq!(sends, 1 + usize::from(MAX_RETRIES));
    assert_eq!(t.error(), Some(TcpError::TimedOut));
    assert_eq!(t.send(&[1]), Err(TcpError::TimedOut));
}

#[test]
fn round_trips_set_the_timeout() {
    // The handshake took 1 ms, so that's where it starts from.
    let mut t = connected();
    assert_eq!(t.srtt, Some(1));
    assert_eq!(t.rttvar, 0);
    assert_eq!(t.send(&[1; 10]), Ok(10));
    let sent = send_next(&mut t, 1000).unwrap();
    assert_eq!(t.on_segment(&seg(5001, sent.seq + 10, TCP_ACK, 4096, &[]), 2000), None);
    // RFC 6298, in integers.
    assert_eq!(t.rttvar, 999 / 4);
    // Rounded up, by what's added to the 7 of the seven-eighths kept.
    assert_eq!(t.srtt, Some(1000_u64.div_ceil(8)));
    assert_eq!(t.rto, 125 + 4 * 249);
}

#[test]
fn a_sample_from_a_segment_sent_twice_isnt_used() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 10]), Ok(10));
    let sent = send_next(&mut t, 10).unwrap();
    let srtt = t.srtt;
    let rto = t.rto;
    let again = send_next(&mut t, 10 + rto).unwrap();
    assert_eq!(again.seq, sent.seq);
    assert_eq!(
        t.on_segment(&seg(5001, sent.seq + 10, TCP_ACK, 4096, &[]), 10 + rto + 1),
        None
    );
    assert_eq!(t.srtt, srtt);
}

#[test]
fn three_duplicate_acks_send_the_lost_segment_at_once() {
    let mut t = connected();
    t.cwnd = 4000;
    assert_eq!(t.send(&[1; 4000]), Ok(4000));
    for _ in 0..4 {
        send_next(&mut t, 2).unwrap();
    }
    let dup = seg(5001, 101, TCP_ACK, 4096, &[]);
    t.snd_wnd = 4096;
    assert_eq!(t.on_segment(&dup, 3), None);
    assert_eq!(t.on_segment(&dup, 3), None);
    assert_eq!(t.next_segment(), None);
    assert_eq!(t.on_segment(&dup, 3), None);
    let again = send_next(&mut t, 3).unwrap();
    assert_eq!((again.seq, again.data_len), (101, 1000));
    // Only that once, and what the ack clock says beyond.
    assert_eq!(t.snd_nxt, 4101);
    // A partial ACK sends the next hole.
    assert_eq!(t.on_segment(&seg(5001, 1101, TCP_ACK, 4096, &[]), 4), None);
    let hole = send_next(&mut t, 4).unwrap();
    assert_eq!(hole.seq, 1101);
    // And the whole lot being acknowledged ends it.
    assert_eq!(t.on_segment(&seg(5001, 4101, TCP_ACK, 4096, &[]), 5), None);
    assert_eq!(t.recover, None);
    assert_eq!(t.cwnd, t.ssthresh);
}

#[test]
fn slow_start_then_congestion_avoidance() {
    let mut t = connected();
    t.snd_wnd = 4096;
    t.ssthresh = 6000;
    let mut cwnd = t.cwnd;
    let mut ack = 101;
    let mut grew_by_a_segment = false;
    let mut grew_by_less = false;
    for round in 0..40 {
        assert_eq!(t.send(&[1; 1000]), Ok(1000));
        ack = t.next_segment().unwrap().seq + 1000;
        send_next(&mut t, round).unwrap();
        assert_eq!(t.on_segment(&seg(5001, ack, TCP_ACK, 4096, &[]), round), None);
        let growth = t.cwnd - cwnd;
        if cwnd < t.ssthresh {
            assert_eq!(growth, 1000);
            grew_by_a_segment = true;
        } else {
            assert!(growth < 1000 && growth > 0, "{growth}");
            grew_by_less = true;
        }
        cwnd = t.cwnd;
    }
    assert!(grew_by_a_segment && grew_by_less, "{ack}");
}

#[test]
fn an_ack_for_what_was_never_sent_is_ignored() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 100]), Ok(100));
    send_next(&mut t, 2).unwrap();
    assert_eq!(t.on_segment(&seg(5001, 5000, TCP_ACK, 4096, &[]), 3), None);
    assert_eq!(t.unacknowledged(), 100);
    assert_eq!(send_next(&mut t, 3).unwrap().flags, TCP_ACK);
}

#[test]
fn an_old_segment_doesnt_change_the_window() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 1000, b"new"), 2), None);
    assert_eq!(t.snd_wnd, 1000);
    // An earlier ACK of the same data, delayed, in the window it had.
    t.snd_wl1 = 5004;
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 9, &[]), 2), None);
    assert_eq!(t.snd_wnd, 1000);
}

#[test]
fn only_the_exact_sequence_number_makes_a_reset_count() {
    let mut t = connected();
    // In the window but not at its start: asked to prove itself with a challenge ACK.
    assert_eq!(t.on_segment(&seg(5002, 0, TCP_RST, 0, &[]), 2), None);
    assert_eq!(t.state(), State::Established);
    assert_eq!(send_next(&mut t, 2).unwrap().ack, 5001);
    // Out of the window: nothing at all.
    assert_eq!(t.on_segment(&seg(1, 0, TCP_RST, 0, &[]), 2), None);
    assert_eq!(t.next_segment(), None);
    assert_eq!(t.state(), State::Established);
    assert_eq!(t.on_segment(&seg(5001, 0, TCP_RST, 0, &[]), 2), None);
    assert_eq!(t.state(), State::Closed);
    assert_eq!(t.error(), Some(TcpError::Reset));
}

#[test]
fn a_syn_in_the_window_gets_a_challenge_not_a_reset() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 0, TCP_SYN, 4096, &[]), 2), None);
    assert_eq!(t.state(), State::Established);
    assert_eq!(send_next(&mut t, 2).unwrap().flags, TCP_ACK);
}

#[test]
fn a_segment_with_no_ack_does_nothing() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 0, 0, 4096, b"data"), 2), None);
    assert!(!t.readable());
}

#[test]
fn closing_first_goes_through_the_states() {
    let mut t = connected();
    assert_eq!(t.send(b"bye"), Ok(3));
    t.shutdown();
    assert_eq!(t.state(), State::FinWait1);
    assert_eq!(t.send(b"no"), Err(TcpError::NotConnected));
    let fin = send_next(&mut t, 2).unwrap();
    assert_eq!(fin.data_len, 3);
    assert_ne!(fin.flags & TCP_FIN, 0);
    assert_eq!(send_next(&mut t, 2), None);
    assert_eq!(t.on_segment(&seg(5001, 105, TCP_ACK, 4096, &[]), 3), None);
    assert_eq!(t.state(), State::FinWait2);
    assert_eq!(t.on_segment(&seg(5001, 105, TCP_ACK | TCP_FIN, 4096, &[]), 4), None);
    assert_eq!(t.state(), State::TimeWait);
    let ack = send_next(&mut t, 4).unwrap();
    assert_eq!(ack.ack, 5002);
    assert_eq!(t.recv(&mut [0; 4]), Ok(0));
    assert_eq!(send_next(&mut t, 4 + TIME_WAIT_MS - 1), None);
    t.tick(4 + TIME_WAIT_MS);
    assert_eq!(t.state(), State::Closed);
    assert_eq!(t.error(), None);
}

#[test]
fn being_closed_on_goes_through_the_other_states() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK | TCP_FIN, 4096, b"bye"), 2), None);
    assert_eq!(t.state(), State::CloseWait);
    assert_eq!(send_next(&mut t, 2).unwrap().ack, 5005);
    let mut out = [0; 10];
    assert_eq!(t.recv(&mut out), Ok(3));
    assert_eq!(t.recv(&mut out), Ok(0));
    // It can still send.
    assert_eq!(t.send(b"data"), Ok(4));
    assert_eq!(send_next(&mut t, 3).unwrap().data_len, 4);
    t.shutdown();
    assert_eq!(t.state(), State::LastAck);
    let fin = send_next(&mut t, 3).unwrap();
    assert_ne!(fin.flags & TCP_FIN, 0);
    assert_eq!(t.on_segment(&seg(5005, 106, TCP_ACK, 4096, &[]), 4), None);
    assert_eq!(t.state(), State::Closed);
    assert_eq!(t.error(), None);
}

#[test]
fn both_closing_at_once_goes_through_closing() {
    let mut t = connected();
    t.shutdown();
    let fin = send_next(&mut t, 2).unwrap();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK | TCP_FIN, 4096, &[]), 3), None);
    assert_eq!(t.state(), State::Closing);
    assert_eq!(t.on_segment(&seg(5002, fin.seq + 1, TCP_ACK, 4096, &[]), 4), None);
    assert_eq!(t.state(), State::TimeWait);
}

#[test]
fn a_fin_that_acks_ours_goes_straight_to_time_wait() {
    let mut t = connected();
    t.shutdown();
    let fin = send_next(&mut t, 2).unwrap();
    assert_eq!(
        t.on_segment(&seg(5001, fin.seq + 1, TCP_ACK | TCP_FIN, 4096, &[]), 3),
        None
    );
    assert_eq!(t.state(), State::TimeWait);
}

#[test]
fn a_fin_is_sent_again_when_it_goes_missing() {
    let mut t = connected();
    t.shutdown();
    let fin = send_next(&mut t, 2).unwrap();
    let rto = t.rto;
    let again = send_next(&mut t, 2 + rto).unwrap();
    assert_eq!(again.seq, fin.seq);
    assert_ne!(again.flags & TCP_FIN, 0);
    assert_eq!(
        t.on_segment(&seg(5001, fin.seq + 1, TCP_ACK, 4096, &[]), 2 + rto + 1),
        None
    );
    assert_eq!(t.state(), State::FinWait2);
}

#[test]
fn a_fin_ahead_of_missing_data_waits_for_it() {
    let mut t = connected();
    assert_eq!(
        t.on_segment(&seg(5006, 101, TCP_ACK | TCP_FIN, 4096, b"world"), 2),
        None
    );
    assert_eq!(t.state(), State::Established);
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"hello"), 3), None);
    assert_eq!(t.state(), State::CloseWait);
    let mut out = [0; 20];
    assert_eq!(t.recv(&mut out), Ok(10));
    assert_eq!(t.recv(&mut out), Ok(0));
    assert_eq!(send_next(&mut t, 3).unwrap().ack, 5012);
}

#[test]
fn a_fin_again_in_time_wait_is_acknowledged_and_starts_the_wait_again() {
    let mut t = connected();
    t.shutdown();
    let fin = send_next(&mut t, 2).unwrap();
    assert_eq!(
        t.on_segment(&seg(5001, fin.seq + 1, TCP_ACK | TCP_FIN, 4096, &[]), 3),
        None
    );
    send_next(&mut t, 3).unwrap();
    assert_eq!(
        t.on_segment(&seg(5001, fin.seq + 1, TCP_ACK | TCP_FIN, 4096, &[]), 1000),
        None
    );
    assert_eq!(send_next(&mut t, 1000).unwrap().ack, 5002);
    t.tick(1000 + TIME_WAIT_MS - 1);
    assert_eq!(t.state(), State::TimeWait);
    t.tick(1000 + TIME_WAIT_MS);
    assert_eq!(t.state(), State::Closed);
}

#[test]
fn closing_with_unread_data_resets_instead() {
    let mut t = connected();
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"unread"), 2), None);
    t.close(3);
    assert_eq!(t.state(), State::Closed);
    let reset = t.next_segment().unwrap();
    assert_ne!(reset.flags & TCP_RST, 0);
    t.segment_sent(&reset, 3);
    assert_eq!(t.next_segment(), None);
}

#[test]
fn data_for_something_closed_resets_it() {
    let mut t = connected();
    t.close(2);
    send_next(&mut t, 2).unwrap();
    assert_eq!(t.state(), State::FinWait1);
    assert_eq!(t.on_segment(&seg(5001, 102, TCP_ACK, 4096, b"too late"), 3), None);
    assert_eq!(t.state(), State::Closed);
    assert_ne!(t.next_segment().unwrap().flags & TCP_RST, 0);
}

#[test]
fn something_closed_can_only_hang_on_for_so_long() {
    let mut t = connected();
    // The far end closes its window, so that the data and the FIN behind it can't go.
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 0, &[]), 2), None);
    assert_eq!(t.send(&[1; 100]), Ok(100));
    t.close(2);
    assert_eq!(t.state(), State::FinWait1);
    t.tick(2 + ORPHAN_MS - 1);
    assert_eq!(t.state(), State::FinWait1);
    t.tick(2 + ORPHAN_MS);
    assert_eq!(t.state(), State::Closed);
}

#[test]
fn a_reset_for_a_closed_port_says_the_right_thing() {
    let with_ack = seg(10, 20, TCP_ACK, 0, b"xx");
    assert_eq!(reset_for(&with_ack), Some(Reset { seq: 20, ack: None }));
    let syn = seg(10, 0, TCP_SYN, 0, &[]);
    assert_eq!(reset_for(&syn), Some(Reset { seq: 0, ack: Some(11) }));
    let data = seg(10, 0, 0, 0, b"xx");
    assert_eq!(reset_for(&data), Some(Reset { seq: 0, ack: Some(12) }));
    let reset = seg(10, 0, TCP_RST, 0, &[]);
    assert_eq!(reset_for(&reset), None);
}

// Now the receive buffer alone, against a reference that simply remembers every byte.

#[test]
fn the_receive_buffer_agrees_with_a_reference_whatever_order_things_come_in() {
    let mut rng = Rng::new(10);
    for _ in 0..500 {
        let mut ring = Box::new(RecvRing::<256>::new());
        let mut stream = 0u64; // Where the first byte in the ring is, in the stream.
        let mut reference = vec![false; 256];
        let mut at_end = 0usize; // Length in order, for the reference.
        for _ in 0..200 {
            if rng.below(3) == 0 {
                let mut out = [0; 256];
                let count = ring.pop(&mut out[..rng.below(100) as usize]);
                for (i, byte) in out[..count].iter().enumerate() {
                    assert_eq!(*byte, (stream + i as u64) as u8);
                }
                stream += count as u64;
                at_end -= count;
                reference.drain(..count);
                reference.resize(256, false);
            } else {
                let window = ring.window();
                let offset = rng.below(window as u64 + 1) as usize;
                let length = (rng.below(40) as usize).min(window - offset);
                let start = stream + (at_end + offset) as u64;
                let data: Vec<u8> = (0..length).map(|i| (start + i as u64) as u8).collect();
                let before = ring.len;
                let moved = ring.insert(offset, &data);
                assert_eq!(ring.len, before + moved);
                // If the ring had no room to note it, nothing's changed, so nor does the reference.
                let kept = ring.ahead[..ring.ahead_count]
                    .iter()
                    .any(|&(from, to)| from as usize <= offset && offset + length <= to as usize)
                    || moved > 0
                    || length == 0;
                if kept {
                    reference[at_end + offset..at_end + offset + length].fill(true);
                }
                let mut in_order = 0;
                while in_order < 256 && reference[in_order] {
                    in_order += 1;
                }
                assert!(
                    ring.len <= in_order,
                    "{} in the ring, but {in_order} have come",
                    ring.len
                );
                at_end = ring.len;
            }
        }
    }
}

// Two connections and a network.

#[derive(Clone)]
struct Packet {
    deliver_at: u64,
    to_b: bool,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    mss: Option<u16>,
    payload: Vec<u8>,
}

struct Network {
    rng: Rng,
    now: u64,
    queue: Vec<Packet>,
    loss: u64,
    duplicate: u64,
    reorder: u64,
    delay: u64,
}

impl Network {
    fn carry(&mut self, packet: Packet) {
        if self.rng.below(100) < self.loss {
            return;
        }
        let mut delivered = packet;
        delivered.deliver_at = self.now + 1 + self.delay;
        if self.rng.below(100) < self.reorder {
            delivered.deliver_at += self.rng.below(50);
        }
        if self.rng.below(100) < self.duplicate {
            let mut copy = delivered.clone();
            copy.deliver_at += self.rng.below(30);
            self.queue.push(copy);
        }
        self.queue.push(delivered);
    }

    fn due(&mut self) -> Vec<Packet> {
        let now = self.now;
        let (due, rest): (Vec<_>, Vec<_>) = self.queue.drain(..).partition(|p| p.deliver_at <= now);
        self.queue = rest;
        due
    }
}

fn pump<const TX: usize, const RX: usize>(t: &mut Tcb<TX, RX>, net: &mut Network, to_b: bool) {
    let now = net.now;
    t.tick(now);
    while let Some(segment) = t.next_segment() {
        let mut payload = vec![0; segment.data_len];
        t.write_data(&segment, &mut payload);
        t.segment_sent(&segment, now);
        net.carry(Packet {
            deliver_at: 0,
            to_b,
            seq: segment.seq,
            ack: segment.ack,
            flags: segment.flags,
            window: segment.window,
            mss: segment.mss,
            payload,
        });
    }
}

fn deliver<const TX: usize, const RX: usize>(t: &mut Tcb<TX, RX>, p: &Packet, now: u64) {
    let segment = Tcp {
        src_port: 1,
        dst_port: 2,
        seq: p.seq,
        ack: p.ack,
        flags: p.flags,
        window: p.window,
        mss: p.mss,
        payload: &p.payload,
    };
    // A reset generated here would go nowhere useful in this model: nothing here is half-open.
    let _ = t.on_segment(&segment, now);
}

struct Stream {
    to_send: Vec<u8>,
    written: usize,
    read: Vec<u8>,
    finished: bool,
}

impl Stream {
    fn new(rng: &mut Rng, length: usize) -> Self {
        let seed = rng.next();
        let mut state = seed | 1;
        let to_send = (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        Self {
            to_send,
            written: 0,
            read: Vec::new(),
            finished: false,
        }
    }
}

fn app<const TX: usize, const RX: usize>(t: &mut Tcb<TX, RX>, mine: &mut Stream, theirs: &mut Stream, rng: &mut Rng) {
    if mine.written < mine.to_send.len() && rng.below(3) != 0 {
        let chunk = 1 + rng.below(3000) as usize;
        let end = (mine.written + chunk).min(mine.to_send.len());
        if let Ok(count) = t.send(&mine.to_send[mine.written..end]) {
            mine.written += count;
        }
    }
    if mine.written == mine.to_send.len() && !mine.finished {
        t.shutdown();
        mine.finished = true;
    }
    if rng.below(3) != 0 {
        let mut out = vec![0; 1 + rng.below(3000) as usize];
        if let Ok(count) = t.recv(&mut out) {
            theirs.read.extend_from_slice(&out[..count]);
        }
    }
}

struct Chaos {
    seed: u64,
    a_to_b: usize,
    b_to_a: usize,
    loss: u64,
    duplicate: u64,
    reorder: u64,
    delay: u64,
    iss: u32,
}

/// Runs a whole connection, with both ends sending and closing, and checks every byte.
fn run_connection<const TX: usize, const RX: usize>(chaos: Chaos) {
    let mut rng = Rng::new(chaos.seed);
    let mut net = Network {
        rng: Rng::new(chaos.seed.wrapping_add(1)),
        now: 0,
        queue: Vec::new(),
        loss: chaos.loss,
        duplicate: chaos.duplicate,
        reorder: chaos.reorder,
        delay: chaos.delay,
    };
    let mut a = Box::new(Tcb::<TX, RX>::new());
    let mut b = Box::new(Tcb::<TX, RX>::new());
    a.connect(chaos.iss, MSS);
    let mut a_stream = Stream::new(&mut rng, chaos.a_to_b);
    let mut b_stream = Stream::new(&mut rng, chaos.b_to_a);
    let mut limit = 0;
    loop {
        limit += 1;
        assert!(
            limit < 4_000_000,
            "stuck: {:?} {:?} at {}, seed {}, errors {:?} {:?}, a una {} nxt {} max {} tx {} rcv {}, b una {} nxt {} max {} tx {} rcv {} rxlen {} fin {:?} wnd {} ",
            a.state(),
            b.state(),
            net.now,
            chaos.seed,
            a.error(),
            b.error(),
            a.snd_una,
            a.snd_nxt,
            a.snd_max,
            a.tx.len,
            a.rcv_nxt,
            b.snd_una,
            b.snd_nxt,
            b.snd_max,
            b.tx.len,
            b.rcv_nxt,
            b.rx.len,
            b.fin_seq,
            a.snd_wnd,
        );
        net.now += 1;
        for packet in net.due() {
            if packet.to_b {
                if b.state() == State::Closed
                    && packet.flags & TCP_SYN != 0
                    && packet.flags & TCP_ACK == 0
                    && b_stream.written == 0
                    && !b_stream.finished
                {
                    let segment = Tcp {
                        src_port: 1,
                        dst_port: 2,
                        seq: packet.seq,
                        ack: 0,
                        flags: packet.flags,
                        window: packet.window,
                        mss: packet.mss,
                        payload: &[],
                    };
                    b.accept_syn(
                        &segment,
                        chaos.iss.wrapping_add(0x4000_0000),
                        MSS,
                        DEFAULT_MSS_V4,
                        net.now,
                    );
                } else {
                    deliver(&mut *b, &packet, net.now);
                }
            } else {
                deliver(&mut *a, &packet, net.now);
            }
        }
        if !matches!(a.state(), State::SynSent | State::SynReceived) {
            app(&mut *a, &mut a_stream, &mut b_stream, &mut rng);
        }
        if !matches!(b.state(), State::SynReceived | State::Closed) {
            let (mine, theirs) = (&mut b_stream, &mut a_stream);
            app(&mut *b, mine, theirs, &mut rng);
        }
        pump(&mut *a, &mut net, true);
        pump(&mut *b, &mut net, false);
        let done = |t: &Tcb<TX, RX>| matches!(t.state(), State::Closed | State::TimeWait);
        if done(&a) && done(&b) && a_stream.finished && b_stream.finished {
            break;
        }
    }
    // Read whatever's left.
    let mut out = vec![0; 8192];
    while let Ok(count) = a.recv(&mut out) {
        if count == 0 {
            break;
        }
        b_stream.read.extend_from_slice(&out[..count]);
    }
    while let Ok(count) = b.recv(&mut out) {
        if count == 0 {
            break;
        }
        a_stream.read.extend_from_slice(&out[..count]);
    }
    assert_eq!(a.error(), None, "seed {}", chaos.seed);
    assert_eq!(b.error(), None, "seed {}", chaos.seed);
    assert_eq!(
        a_stream.read.len(),
        a_stream.to_send.len(),
        "a to b, seed {}",
        chaos.seed
    );
    assert!(
        a_stream.read == a_stream.to_send,
        "a to b corrupted, seed {}",
        chaos.seed
    );
    assert_eq!(
        b_stream.read.len(),
        b_stream.to_send.len(),
        "b to a, seed {}",
        chaos.seed
    );
    assert!(
        b_stream.read == b_stream.to_send,
        "b to a corrupted, seed {}",
        chaos.seed
    );
}

#[test]
fn a_perfect_network_carries_everything() {
    for seed in 0..10 {
        run_connection::<4096, 4096>(Chaos {
            seed,
            a_to_b: 20_000,
            b_to_a: 20_000,
            loss: 0,
            duplicate: 0,
            reorder: 0,
            delay: 2,
            iss: 1000,
        });
    }
}

#[test]
fn loss_alone_only_costs_time() {
    for seed in 0..30 {
        run_connection::<4096, 4096>(Chaos {
            seed,
            a_to_b: 10_000,
            b_to_a: 3000,
            loss: 5 + seed % 15,
            duplicate: 0,
            reorder: 0,
            delay: 3,
            iss: 7777,
        });
    }
}

#[test]
fn reordering_and_duplicates_alone_change_nothing_either() {
    for seed in 0..30 {
        run_connection::<4096, 4096>(Chaos {
            seed,
            a_to_b: 10_000,
            b_to_a: 10_000,
            loss: 0,
            duplicate: 20,
            reorder: 40,
            delay: 2,
            iss: 1,
        });
    }
}

#[test]
fn everything_at_once_with_random_settings_and_sizes() {
    let mut rng = Rng::new(99);
    for seed in 0..150 {
        let chaos = Chaos {
            seed: 1000 + seed,
            a_to_b: rng.below(30_000) as usize,
            b_to_a: rng.below(30_000) as usize,
            loss: rng.below(15),
            duplicate: rng.below(25),
            reorder: rng.below(50),
            delay: rng.below(40),
            iss: rng.next() as u32,
        };
        match seed % 3 {
            0 => run_connection::<4096, 4096>(chaos),
            1 => run_connection::<1500, 8192>(chaos),
            _ => run_connection::<8192, 1500>(chaos),
        }
    }
}

#[test]
fn sequence_numbers_wrapping_mid_transfer_change_nothing() {
    for seed in 0..20 {
        run_connection::<4096, 4096>(Chaos {
            seed,
            a_to_b: 20_000,
            b_to_a: 20_000,
            loss: 5,
            duplicate: 5,
            reorder: 20,
            delay: 2,
            // Both directions wrap, as the second end's ISS is half of the space away.
            iss: (0xffff_e000u32 + (seed as u32)) ^ if seed % 2 == 0 { 0 } else { 0x4000_0000 },
        });
    }
}

#[test]
fn a_window_one_segment_long_still_works() {
    for seed in 0..10 {
        run_connection::<1000, 1000>(Chaos {
            seed,
            a_to_b: 5000,
            b_to_a: 5000,
            loss: 10,
            duplicate: 10,
            reorder: 30,
            delay: 2,
            iss: 3,
        });
    }
}

/// With an attacker who sees nothing: nothing it guesses at may make the connection deliver a wrong
/// byte, unless it hits the receive window, which is what it would take. So what it sends here is kept
/// out of the window, and has to have no effect on either stream at all.
#[test]
fn segments_outside_the_window_do_nothing_to_a_live_connection() {
    for seed in 0..40 {
        let mut rng = Rng::new(seed);
        let mut net = Network {
            rng: Rng::new(seed + 1),
            now: 0,
            queue: Vec::new(),
            loss: 3,
            duplicate: 3,
            reorder: 10,
            delay: 2,
        };
        let mut a = Box::new(Small::new());
        let mut b = Box::new(Small::new());
        a.connect(77, MSS);
        let mut a_stream = Stream::new(&mut rng, 15_000);
        let mut b_stream = Stream::new(&mut rng, 0);
        b_stream.finished = true;
        for _ in 0..200_000 {
            net.now += 1;
            for packet in net.due() {
                if packet.to_b {
                    if b.state() == State::Closed && packet.flags == TCP_SYN {
                        let segment = Tcp {
                            src_port: 1,
                            dst_port: 2,
                            seq: packet.seq,
                            ack: 0,
                            flags: TCP_SYN,
                            window: packet.window,
                            mss: packet.mss,
                            payload: &[],
                        };
                        b.accept_syn(&segment, 0x8000_0000, MSS, DEFAULT_MSS_V4, net.now);
                    } else {
                        deliver(&mut *b, &packet, net.now);
                    }
                } else {
                    deliver(&mut *a, &packet, net.now);
                }
            }
            // The attacker: far outside the window of whichever it's aimed at.
            let target_rcv = if rng.below(2) == 0 { b.rcv_nxt } else { a.rcv_nxt };
            let evil = Packet {
                deliver_at: 0,
                to_b: rng.below(2) == 0,
                seq: target_rcv.wrapping_add(0x10000 + rng.below(0x7000_0000) as u32),
                ack: rng.next() as u32,
                flags: (rng.below(64) as u8) & !TCP_SYN,
                window: rng.next() as u16,
                mss: None,
                payload: vec![0xee; rng.below(50) as usize],
            };
            let established = |t: &Small| !matches!(t.state(), State::Closed | State::SynSent | State::SynReceived);
            if established(&a) && established(&b) {
                if evil.to_b {
                    deliver(&mut *b, &evil, net.now);
                } else {
                    deliver(&mut *a, &evil, net.now);
                }
            }
            if !matches!(a.state(), State::SynSent | State::SynReceived) {
                app(&mut *a, &mut a_stream, &mut b_stream, &mut rng);
            }
            if b.state() != State::Closed && b.state() != State::SynReceived {
                let mut scratch = Stream::new(&mut rng, 0);
                scratch.finished = true;
                let (theirs, _) = (&mut a_stream, ());
                let mut out = vec![0; 4096];
                if let Ok(count) = b.recv(&mut out) {
                    theirs.read.extend_from_slice(&out[..count]);
                }
                if a.state() != State::Established && !b_stream.written > 0 {
                    b.shutdown();
                }
                drop(scratch);
            }
            pump(&mut *a, &mut net, true);
            pump(&mut *b, &mut net, false);
            if matches!(a.state(), State::Closed | State::TimeWait)
                && matches!(b.state(), State::Closed | State::TimeWait)
            {
                break;
            }
        }
        assert_eq!(a.error(), None, "seed {seed}");
        assert_eq!(b.error(), None, "seed {seed}");
        assert_eq!(a_stream.read.len(), a_stream.to_send.len(), "seed {seed}");
        assert!(a_stream.read == a_stream.to_send, "seed {seed}");
    }
}

/// Anything at all, in any state, with what the connection believes kept consistent.
#[test]
fn no_sequence_of_segments_breaks_anything() {
    let mut rng = Rng::new(123);
    for round in 0..300 {
        let mut t = if round % 2 == 0 { connected() } else { accepted() };
        let mut now = 10;
        for _ in 0..2000 {
            now += rng.below(100);
            let near = match rng.below(4) {
                0 => t.rcv_nxt,
                1 => t.rcv_nxt.wrapping_add(rng.below(5000) as u32),
                2 => t.rcv_nxt.wrapping_sub(rng.below(5000) as u32),
                _ => rng.next() as u32,
            };
            let ack = match rng.below(4) {
                0 => t.snd_una,
                1 => t.snd_nxt,
                2 => t.snd_una.wrapping_add(rng.below(5000) as u32),
                _ => rng.next() as u32,
            };
            let payload = vec![rng.next() as u8; rng.below(1500) as usize];
            let flags = match rng.below(3) {
                0 => TCP_ACK,
                1 => rng.below(64) as u8,
                _ => TCP_ACK | (rng.below(16) as u8),
            };
            let segment = Tcp {
                src_port: 1,
                dst_port: 2,
                seq: near,
                ack,
                flags,
                window: rng.next() as u16,
                mss: if rng.below(2) == 0 {
                    Some(rng.next() as u16)
                } else {
                    None
                },
                payload: &payload,
            };
            let _ = t.on_segment(&segment, now);
            match rng.below(6) {
                0 => {
                    let _ = t.send(&[1; 700]);
                }
                1 => {
                    let _ = t.recv(&mut [0; 700]);
                }
                2 => t.shutdown(),
                _ => {}
            }
            t.tick(now);
            let mut guard = 0;
            while let Some(out) = t.next_segment() {
                guard += 1;
                assert!(guard < 1000, "it never stops sending: {out:?}");
                let mut data = vec![0; out.data_len];
                assert!(
                    out.data_offset + out.data_len <= t.tx.len,
                    "{out:?} with {} buffered",
                    t.tx.len
                );
                t.write_data(&out, &mut data);
                t.segment_sent(&out, now);
            }
            assert!(t.tx.len <= 4096);
            assert!(t.rx.len <= 4096);
            assert!(t.rx.ahead_count <= MAX_OUT_OF_ORDER);
            assert!(seq_le(t.snd_una, t.snd_nxt), "{} {}", t.snd_una, t.snd_nxt);
            assert!(seq_le(t.snd_nxt, t.snd_max), "{} {}", t.snd_nxt, t.snd_max);
        }
    }
}

#[test]
fn the_connection_after_a_reset_starts_clean() {
    let mut t = connected();
    assert_eq!(t.send(&[1; 100]), Ok(100));
    assert_eq!(t.on_segment(&seg(5001, 101, TCP_ACK, 4096, b"hi"), 2), None);
    t.reset();
    t.connect(9000, MSS);
    assert_eq!(t.unread(), 0);
    assert_eq!(t.unacknowledged(), 0);
    assert_eq!(t.next_segment().unwrap().seq, 9000);
}

#[test]
fn deadlines_are_said_ahead_of_time() {
    let mut t = connected();
    assert_eq!(t.next_deadline(), None);
    assert_eq!(t.send(&[1; 10]), Ok(10));
    send_next(&mut t, 100).unwrap();
    assert_eq!(t.next_deadline(), Some(100 + t.rto));
    assert_eq!(t.on_segment(&seg(5001, 111, TCP_ACK, 4096, &[1; 10]), 101), None);
    assert_eq!(t.next_deadline(), Some(101 + DELAYED_ACK_MS));
}
