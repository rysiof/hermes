use super::*;
use crate::testutil::Rng;
use std::collections::{BTreeMap, BTreeSet};
use std::vec;
use std::vec::Vec;

struct Owned;

impl Payload for Owned {
    type Tx = Vec<u8>;
    type Rx = Vec<u8>;
    type Callback = u32;
}

type Ctx = Rtio<Owned, 16, 16, 1>;

const A: IodevId = IodevId(0);
const B: IodevId = IodevId(1);

fn start_iodev(rtio: &mut Ctx) -> Option<(IodevId, Handle)> {
    match rtio.next_start()? {
        Start::Iodev { iodev, head } => Some((iodev, head)),
        _ => panic!("expected an iodev's start"),
    }
}

/// Does what a simple device would to every request of a unit: a read is filled with its own
/// position, a pooled read with 0xaa, and the result is the bytes of the first.
fn serve<const N: usize, const C: usize, const W: usize>(rtio: &mut Rtio<Owned, N, C, W>, head: Handle) -> usize {
    let mut at = Some(head);
    let mut moved = None;
    while let Some(handle) = at {
        let op = rtio.take_op(handle).expect("a started request has its operation");
        let len = match &op {
            Op::Read(rx) | Op::Transceive { rx, .. } => rx.len(),
            Op::Write(tx) => tx.len(),
            Op::TinyWrite(tiny) => tiny.as_slice().len(),
            Op::ReadPool { .. } => rtio.pool_grant(handle).unwrap().1,
            _ => 0,
        };
        let op = match op {
            Op::Read(mut rx) => {
                rx.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
                Op::Read(rx)
            }
            other => other,
        };
        rtio.restore_op(handle, op);
        moved.get_or_insert(len);
        at = rtio.txn_next(handle);
    }
    moved.unwrap_or(0)
}

fn drain(rtio: &mut Ctx) -> Vec<Cqe<Owned>> {
    core::iter::from_fn(|| rtio.consume()).collect()
}

fn results(cqes: &[Cqe<Owned>]) -> Vec<(usize, RtioResult)> {
    cqes.iter().map(|c| (c.userdata, c.result)).collect()
}

#[test]
fn a_nop_with_no_iodev_finishes_as_soon_as_its_turn_comes() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::nop().userdata(7)).unwrap();
    assert_eq!(rtio.submit(), Ok(1));
    assert!(rtio.next_start().is_none());
    assert_eq!(results(&drain(&mut rtio)), [(7, Ok(0))]);
    assert_eq!(rtio.in_use(), 0);
}

#[test]
fn a_read_gives_its_buffer_back_filled() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::read(A, vec![0; 4]).userdata(1)).unwrap();
    rtio.submit().unwrap();
    let (iodev, head) = start_iodev(&mut rtio).unwrap();
    assert_eq!(iodev, A);
    let moved = serve(&mut rtio, head);
    rtio.complete(head, Ok(moved)).unwrap();
    let cqe = rtio.consume().unwrap();
    assert_eq!(cqe.result, Ok(4));
    match cqe.buf {
        CqeBuf::Rx(rx) => assert_eq!(rx, [0, 1, 2, 3]),
        _ => panic!("the buffer should come back"),
    }
    // Finished is finished: a second completion is refused.
    assert_eq!(rtio.complete(head, Ok(0)), Err(RtioError::Invalid));
}

#[test]
fn a_tiny_write_is_at_most_seven_bytes() {
    assert!(Sqe::<Owned>::tiny_write(A, &[1; 8]).is_none());
    let sqe = Sqe::<Owned>::tiny_write(A, &[1, 2, 3]).unwrap();
    assert!(matches!(sqe.op, Op::TinyWrite(t) if t.as_slice() == [1, 2, 3]));
}

#[test]
fn a_chain_holds_each_back_until_the_one_before_is_done() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![1]).chained().userdata(1)).unwrap();
    rtio.prepare(Sqe::write(B, vec![2, 2]).chained().userdata(2)).unwrap();
    rtio.prepare(Sqe::write(A, vec![3, 3, 3]).userdata(3)).unwrap();
    rtio.submit().unwrap();
    for (expected_iodev, userdata) in [(A, 1), (B, 2), (A, 3)] {
        let (iodev, head) = start_iodev(&mut rtio).unwrap();
        assert_eq!(iodev, expected_iodev);
        // Nothing else may start while this one's going.
        assert!(rtio.next_start().is_none());
        rtio.complete(head, Ok(userdata)).unwrap();
    }
    assert_eq!(results(&drain(&mut rtio)), [(1, Ok(1)), (2, Ok(2)), (3, Ok(3))]);
}

#[test]
fn a_failure_cancels_the_rest_of_its_chain_and_gives_their_buffers_back() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![1]).chained().userdata(1)).unwrap();
    rtio.prepare(Sqe::read(A, vec![0; 2]).chained().userdata(2)).unwrap();
    rtio.prepare(Sqe::nop().userdata(3)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.complete(head, Err(RtioError::Io(5))).unwrap();
    assert!(rtio.next_start().is_none());
    let cqes = drain(&mut rtio);
    assert_eq!(
        results(&cqes),
        [
            (1, Err(RtioError::Io(5))),
            (2, Err(RtioError::Canceled)),
            (3, Err(RtioError::Canceled))
        ]
    );
    assert!(matches!(&cqes[1].buf, CqeBuf::Rx(rx) if rx.len() == 2));
    assert_eq!(rtio.in_use(), 0);
}

#[test]
fn a_transaction_goes_to_its_iodev_as_one_and_each_part_completes() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::tiny_write(A, &[0x10]).unwrap().transaction().userdata(1))
        .unwrap();
    rtio.prepare(Sqe::read(A, vec![0; 3]).userdata(2)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    let second = rtio.txn_next(head).unwrap();
    assert!(rtio.txn_next(second).is_none());
    // Only the first of a unit completes it.
    assert_eq!(rtio.complete(second, Ok(0)), Err(RtioError::Invalid));
    rtio.complete(head, Ok(4)).unwrap();
    assert_eq!(results(&drain(&mut rtio)), [(1, Ok(4)), (2, Ok(4))]);
}

#[test]
fn a_failed_transaction_says_so_first_and_cancels_the_rest() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![1]).transaction().userdata(1)).unwrap();
    rtio.prepare(Sqe::write(A, vec![2]).transaction().userdata(2)).unwrap();
    rtio.prepare(Sqe::read(A, vec![0]).chained().userdata(3)).unwrap();
    rtio.prepare(Sqe::nop().userdata(4)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.complete(head, Err(RtioError::Timeout)).unwrap();
    assert_eq!(
        results(&drain(&mut rtio)),
        [
            (1, Err(RtioError::Timeout)),
            (2, Err(RtioError::Canceled)),
            (3, Err(RtioError::Canceled)),
            (4, Err(RtioError::Canceled))
        ]
    );
}

#[test]
fn an_iodev_gets_one_unit_at_a_time_the_most_urgent_first() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![]).priority(PRIO_LOW).userdata(1))
        .unwrap();
    rtio.prepare(Sqe::write(A, vec![]).userdata(2)).unwrap();
    rtio.prepare(Sqe::write(A, vec![]).priority(PRIO_HIGH).userdata(3))
        .unwrap();
    rtio.prepare(Sqe::write(A, vec![]).userdata(4)).unwrap();
    rtio.prepare(Sqe::write(B, vec![]).priority(PRIO_LOW).userdata(5))
        .unwrap();
    rtio.submit().unwrap();
    let mut order = Vec::new();
    // B's is free to go alongside A's.
    let (first, first_head) = start_iodev(&mut rtio).unwrap();
    let (second, second_head) = start_iodev(&mut rtio).unwrap();
    assert_eq!((first, second), (A, B));
    assert!(rtio.next_start().is_none());
    rtio.complete(second_head, Ok(0)).unwrap();
    rtio.complete(first_head, Ok(0)).unwrap();
    while let Some((_, head)) = start_iodev(&mut rtio) {
        assert!(rtio.next_start().is_none());
        rtio.complete(head, Ok(0)).unwrap();
    }
    order.extend(drain(&mut rtio).iter().map(|c| c.userdata));
    assert_eq!(order, [5, 3, 2, 4, 1]);
}

#[test]
fn a_callback_is_told_how_the_one_before_went() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::read(A, vec![0; 5]).chained()).unwrap();
    rtio.prepare(Sqe::callback(42, 9).chained().userdata(2)).unwrap();
    rtio.prepare(Sqe::delay(3).userdata(3)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.complete(head, Ok(5)).unwrap();
    let Some(Start::Callback {
        handle,
        call,
        arg,
        last,
    }) = rtio.next_start()
    else {
        panic!("the callback's next")
    };
    assert_eq!((call, arg, last), (42, 9, Ok(5)));
    rtio.complete(handle, Ok(0)).unwrap();
    let Some(Start::Delay { handle, ticks }) = rtio.next_start() else {
        panic!("then the delay")
    };
    assert_eq!(ticks, 3);
    rtio.complete(handle, Ok(0)).unwrap();
    assert_eq!(rtio.cq_len(), 3);
}

#[test]
fn a_pooled_read_holds_its_blocks_until_they_are_released() {
    let mut rtio = Ctx::with_pool(16, 4);
    rtio.prepare(Sqe::read_pool(A, 1, 40).userdata(1)).unwrap();
    rtio.prepare(Sqe::read_pool(B, 32, 64).userdata(2)).unwrap();
    rtio.submit().unwrap();
    let (_, first) = start_iodev(&mut rtio).unwrap();
    assert_eq!(rtio.pool_grant(first), Some((0, 40)));
    // Only one block's left, and the second wants two at least.
    assert!(rtio.next_start().is_none());
    let cqes = drain(&mut rtio);
    assert_eq!(results(&cqes), [(2, Err(RtioError::NoMemory))]);
    rtio.set_filled(first, 10);
    rtio.complete(first, Ok(10)).unwrap();
    let cqe = rtio.consume().unwrap();
    let CqeBuf::Pool(buf) = cqe.buf else {
        panic!("a pooled read's buffer")
    };
    assert_eq!(rtio.pool_range(&buf), Some((0, 10)));
    assert_eq!(rtio.pool_capacity(&buf), 48);
    assert_eq!(rtio.pool().unwrap().stats().allocated, 3);
    rtio.release(buf);
    assert_eq!(rtio.pool().unwrap().stats().allocated, 0);
}

#[test]
fn a_pooled_read_that_fails_gives_its_blocks_back_at_once() {
    let mut rtio = Ctx::with_pool(16, 4);
    rtio.prepare(Sqe::read_pool(A, 1, 64)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.complete(head, Err(RtioError::Io(1))).unwrap();
    assert!(matches!(rtio.consume().unwrap().buf, CqeBuf::None));
    assert_eq!(rtio.pool().unwrap().stats().allocated, 0);
}

#[test]
fn a_multishot_read_goes_round_with_new_memory_until_cancelled() {
    let mut rtio = Ctx::with_pool(8, 8);
    let handle = rtio.prepare(Sqe::read_multishot(A, 8, 16).userdata(5)).unwrap();
    rtio.submit().unwrap();
    let mut held = Vec::new();
    for round in 0..3 {
        let (_, head) = start_iodev(&mut rtio).unwrap();
        assert_eq!(head, handle, "it's the same request each round");
        let (offset, len) = rtio.pool_grant(head).unwrap();
        assert_eq!(
            (offset, len),
            (round * 16, 16),
            "a new buffer, as the old ones aren't released"
        );
        rtio.complete(head, Ok(16)).unwrap();
        let cqe = rtio.consume().unwrap();
        assert_eq!((cqe.userdata, cqe.result), (5, Ok(16)));
        let CqeBuf::Pool(buf) = cqe.buf else {
            panic!("each round has its buffer")
        };
        held.push(buf);
    }
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.cancel(handle).unwrap();
    assert!(rtio.is_canceled(head));
    // What it finished with goes, and the stream says it's stopped.
    rtio.complete(head, Ok(16)).unwrap();
    assert!(rtio.next_start().is_none());
    let cqe = rtio.consume().unwrap();
    assert_eq!(cqe.result, Err(RtioError::Canceled));
    assert!(matches!(cqe.buf, CqeBuf::None));
    assert_eq!(rtio.pool().unwrap().stats().allocated, 6);
    for buf in held {
        rtio.release(buf);
    }
    assert_eq!(rtio.pool().unwrap().stats().allocated, 0);
    assert_eq!(rtio.in_use(), 0);
    assert_eq!(rtio.cancel(handle), Err(RtioError::Invalid));
}

#[test]
fn a_multishot_read_goes_round_again_however_its_iodev_handles_the_operation() {
    let mut rtio = Ctx::with_pool(8, 8);
    rtio.prepare(Sqe::read_multishot(A, 8, 8)).unwrap();
    rtio.submit().unwrap();
    for _ in 0..3 {
        let (_, head) = start_iodev(&mut rtio).unwrap();
        // Taken, and never given back, as an iodev that only wants the pool's memory might.
        assert!(matches!(rtio.take_op(head), Some(Op::ReadPool { min: 8, max: 8 })));
        rtio.complete(head, Ok(8)).unwrap();
        let CqeBuf::Pool(buf) = rtio.consume().unwrap().buf else {
            panic!()
        };
        rtio.release(buf);
    }
}

#[test]
fn a_multishot_read_stops_when_the_pool_runs_out() {
    let mut rtio = Ctx::with_pool(8, 2);
    rtio.prepare(Sqe::read_multishot(A, 8, 8)).unwrap();
    rtio.submit().unwrap();
    let mut held = Vec::new();
    for _ in 0..2 {
        let (_, head) = start_iodev(&mut rtio).unwrap();
        rtio.complete(head, Ok(8)).unwrap();
        let CqeBuf::Pool(buf) = rtio.consume().unwrap().buf else {
            panic!()
        };
        held.push(buf);
    }
    assert!(rtio.next_start().is_none());
    assert_eq!(rtio.consume().unwrap().result, Err(RtioError::NoMemory));
    assert_eq!(rtio.in_use(), 0);
}

#[test]
fn what_is_cancelled_before_it_starts_never_does_and_takes_its_chain_with_it() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![1]).userdata(1)).unwrap();
    let second = rtio.prepare(Sqe::write(A, vec![2]).chained().userdata(2)).unwrap();
    rtio.prepare(Sqe::write(B, vec![3]).userdata(3)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    // The second is waiting for A, and is cancelled anyway: it doesn't wait for A to be free.
    rtio.cancel(second).unwrap();
    assert!(rtio.next_start().is_none());
    rtio.complete(head, Ok(1)).unwrap();
    let cqes = drain(&mut rtio);
    assert_eq!(
        results(&cqes),
        [(2, Err(RtioError::Canceled)), (3, Err(RtioError::Canceled)), (1, Ok(1))]
    );
}

#[test]
fn what_is_cancelled_while_running_is_told_and_its_chain_stops() {
    let mut rtio = Ctx::new();
    let first = rtio.prepare(Sqe::write(A, vec![1]).chained().userdata(1)).unwrap();
    rtio.prepare(Sqe::write(A, vec![2]).userdata(2)).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    assert!(!rtio.is_canceled(head));
    assert_eq!(rtio.running_on(first), Some((A, head)), "so that the iodev can be told");
    rtio.cancel(first).unwrap();
    assert!(rtio.is_canceled(head));
    // The device finished anyway, which is what it said.
    rtio.complete(head, Ok(1)).unwrap();
    assert!(rtio.next_start().is_none());
    assert_eq!(results(&drain(&mut rtio)), [(1, Ok(1)), (2, Err(RtioError::Canceled))]);
}

#[test]
fn cancelling_part_of_a_transaction_cancels_it_all() {
    let mut rtio = Ctx::new();
    rtio.prepare(Sqe::write(A, vec![1]).transaction().userdata(1)).unwrap();
    let member = rtio.prepare(Sqe::write(A, vec![2]).userdata(2)).unwrap();
    rtio.cancel(member).unwrap();
    rtio.submit().unwrap();
    assert!(rtio.next_start().is_none());
    assert_eq!(
        results(&drain(&mut rtio)),
        [(1, Err(RtioError::Canceled)), (2, Err(RtioError::Canceled))]
    );
}

#[test]
fn a_handle_to_a_reused_slot_refers_to_nothing() {
    let mut rtio = Ctx::new();
    let old = rtio.prepare(Sqe::nop()).unwrap();
    rtio.submit().unwrap();
    rtio.next_start();
    rtio.consume().unwrap();
    let new = rtio.prepare(Sqe::write(A, vec![])).unwrap();
    assert_ne!(old, new);
    assert_eq!(rtio.cancel(old), Err(RtioError::Invalid));
    assert!(!rtio.is_canceled(new));
}

#[test]
fn submissions_that_make_no_sense_are_refused_whole() {
    type Build = fn() -> Vec<Sqe<Owned>>;
    let cases: [(&str, Build); 8] = [
        ("chained at the end", || vec![Sqe::nop(), Sqe::nop().chained()]),
        ("a transaction at the end", || vec![Sqe::write(A, vec![]).transaction()]),
        ("both at once", || {
            vec![Sqe::write(A, vec![]).transaction().chained(), Sqe::write(A, vec![])]
        }),
        ("a transaction over two iodevs", || {
            vec![Sqe::write(A, vec![]).transaction(), Sqe::write(B, vec![])]
        }),
        ("a callback in a transaction", || {
            vec![Sqe::write(A, vec![]).transaction(), Sqe::callback(0, 0)]
        }),
        ("a delay with an iodev", || {
            let mut sqe = Sqe::delay(1);
            sqe.iodev = Some(A);
            vec![sqe]
        }),
        ("multishot that isn't a pooled read", || {
            vec![Sqe::write(A, vec![]).with_flags(Flags::MULTISHOT)]
        }),
        ("a pooled read with no pool", || vec![Sqe::read_pool(A, 1, 8)]),
    ];
    for (what, build) in cases {
        let mut rtio = Ctx::new();
        let sqes = build();
        let count = sqes.len();
        for sqe in sqes {
            rtio.prepare(sqe).unwrap();
        }
        assert_eq!(rtio.submit(), Err(RtioError::Invalid), "{what}");
        assert!(rtio.next_start().is_none(), "{what}");
        assert_eq!(rtio.drop_prepared(), count, "{what}");
        assert_eq!(rtio.in_use(), 0, "{what}");
    }
    let mut rtio = Ctx::with_pool(8, 1);
    rtio.prepare(Sqe::read_multishot(A, 8, 8).chained()).unwrap();
    rtio.prepare(Sqe::nop()).unwrap();
    assert_eq!(rtio.submit(), Err(RtioError::Invalid));
    let mut bad = Ctx::with_pool(8, 1);
    bad.prepare(Sqe::read_pool(A, 9, 8)).unwrap();
    assert_eq!(bad.submit(), Err(RtioError::Invalid));
}

#[test]
fn every_slot_can_be_used_and_no_more() {
    let mut rtio = Ctx::new();
    for _ in 0..16 {
        rtio.prepare(Sqe::nop()).unwrap();
    }
    assert_eq!(rtio.prepare(Sqe::nop()).err(), Some(RtioError::NoMemory));
}

#[test]
fn completions_that_find_the_queue_full_are_counted_and_their_memory_returned() {
    let mut rtio: Rtio<Owned, 4, 1, 1> = Rtio::with_pool(8, 4);
    rtio.prepare(Sqe::read_pool(A, 8, 8)).unwrap();
    rtio.prepare(Sqe::read_pool(B, 8, 8)).unwrap();
    rtio.submit().unwrap();
    let Some(Start::Iodev { head: a, .. }) = rtio.next_start() else {
        panic!()
    };
    let Some(Start::Iodev { head: b, .. }) = rtio.next_start() else {
        panic!()
    };
    rtio.complete(a, Ok(8)).unwrap();
    rtio.complete(b, Ok(8)).unwrap();
    assert_eq!(rtio.stats().overflowed, 1);
    assert_eq!(rtio.pool().unwrap().stats().allocated, 1);
}

#[test]
fn no_response_means_no_completion() {
    let mut rtio = Ctx::with_pool(8, 4);
    rtio.prepare(Sqe::nop().no_response()).unwrap();
    rtio.prepare(Sqe::read_pool(A, 8, 8).no_response()).unwrap();
    rtio.submit().unwrap();
    let (_, head) = start_iodev(&mut rtio).unwrap();
    rtio.complete(head, Ok(8)).unwrap();
    assert_eq!(rtio.cq_len(), 0);
    assert_eq!(rtio.stats().completed, 2);
    assert_eq!(rtio.pool().unwrap().stats().allocated, 0);
}

/// Random chains and transactions over three iodevs, finished in random order with random results
/// and random cancellations, against what the rules say should come of each.
#[test]
fn random_work_keeps_to_the_rules() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    struct Planned {
        userdata: usize,
        chain: usize,
        link: usize,
        unit: usize,
        iodev: Option<IodevId>,
    }
    for seed in 0..300 {
        let mut rng = Rng::new(seed);
        let mut rtio: Rtio<Owned, 40, 40, 2> = Rtio::with_pool(8, 64);
        let mut planned: Vec<Planned> = Vec::new();
        let mut handles = Vec::new();
        let mut userdata = 0;
        let mut unit = 0;
        let chains = 1 + rng.pick(3);
        for chain in 0..chains {
            let links = 1 + rng.pick(3);
            for link in 0..links {
                let iodev = IodevId(rng.pick(3) as u8);
                let members = if rng.pick(3) == 0 { 2 + rng.pick(2) } else { 1 };
                let kind = rng.pick(4);
                for member in 0..members {
                    let mut sqe: Sqe<Owned> = if members == 1 && kind == 0 {
                        Sqe::nop()
                    } else if kind == 1 {
                        Sqe::read_pool(iodev, 1, 16)
                    } else {
                        Sqe::read(iodev, vec![0; 2])
                    };
                    sqe = sqe.userdata(userdata).priority(rng.pick(3) as u8);
                    if member + 1 < members {
                        sqe = sqe.transaction();
                    } else if link + 1 < links {
                        sqe = sqe.chained();
                    }
                    planned.push(Planned {
                        userdata,
                        chain,
                        link,
                        unit,
                        iodev: sqe.iodev,
                    });
                    handles.push(rtio.prepare(sqe).unwrap());
                    userdata += 1;
                }
                unit += 1;
            }
        }
        rtio.submit().unwrap();
        // What's running, by its iodev; when each unit started and finished, in steps.
        let mut running: BTreeMap<u8, (Handle, usize)> = BTreeMap::new();
        let mut started: BTreeMap<usize, usize> = BTreeMap::new();
        let mut finished: BTreeMap<usize, usize> = BTreeMap::new();
        let mut failed_units: BTreeSet<usize> = BTreeSet::new();
        let mut canceled_units: BTreeSet<usize> = BTreeSet::new();
        let mut cqes: Vec<Cqe<Owned>> = Vec::new();
        let unit_of = |handle: Handle, handles: &[Handle]| handles.iter().position(|&h| h == handle).unwrap();
        for step in 0..1000 {
            while let Some(start) = rtio.next_start() {
                let Start::Iodev { iodev, head } = start else {
                    panic!("only iodevs here")
                };
                assert!(!running.contains_key(&iodev.0), "seed {seed}: two units on one iodev");
                let first = &planned[unit_of(head, &handles)];
                assert_eq!(first.iodev, Some(iodev));
                // Everything before it in its chain has finished well.
                for before in planned.iter().filter(|p| p.chain == first.chain && p.link < first.link) {
                    // A nop with no iodev is finished by the executor itself, on the way to this.
                    let done = finished.contains_key(&before.unit) || before.iodev.is_none();
                    assert!(done, "seed {seed}: started before its chain");
                    assert!(
                        !failed_units.contains(&before.unit),
                        "seed {seed}: started after a failure"
                    );
                }
                started.insert(first.unit, step);
                serve(&mut rtio, head);
                running.insert(iodev.0, (head, first.unit));
            }
            cqes.extend(core::iter::from_fn(|| rtio.consume()));
            if rng.pick(5) == 0 {
                let victim = rng.pick(handles.len());
                if rtio.cancel(handles[victim]).is_ok() {
                    canceled_units.insert(planned[victim].unit);
                }
            }
            if running.is_empty() {
                if rtio.in_use() == 0 {
                    break;
                }
                continue;
            }
            let keys: Vec<u8> = running.keys().copied().collect();
            let key = keys[rng.pick(keys.len())];
            let (head, unit) = running.remove(&key).unwrap();
            let result = if rng.pick(4) == 0 { Err(RtioError::Io(1)) } else { Ok(2) };
            if result.is_err() {
                failed_units.insert(unit);
            }
            finished.insert(unit, step);
            rtio.complete(head, result).unwrap();
        }
        cqes.extend(core::iter::from_fn(|| rtio.consume()));
        assert_eq!(rtio.in_use(), 0, "seed {seed}: something never finished");
        assert_eq!(cqes.len(), planned.len(), "seed {seed}: one completion each");
        let by_userdata: BTreeMap<usize, &Cqe<Owned>> = cqes.iter().map(|c| (c.userdata, c)).collect();
        assert_eq!(by_userdata.len(), planned.len(), "seed {seed}: none twice");
        for p in &planned {
            let cqe = by_userdata[&p.userdata];
            let earlier_failed = planned
                .iter()
                .any(|q| q.chain == p.chain && q.link < p.link && (failed_units.contains(&q.unit)));
            if cqe.result.is_ok() {
                assert!(!earlier_failed, "seed {seed}: ok after a failure in its chain");
                assert!(!failed_units.contains(&p.unit));
            }
            if started.contains_key(&p.unit) && !earlier_failed && !failed_units.contains(&p.unit) {
                assert!(
                    cqe.result.is_ok(),
                    "seed {seed}: {:?} ran well and says {:?}",
                    p,
                    cqe.result
                );
            }
        }
        for cqe in cqes {
            if let CqeBuf::Pool(buf) = cqe.buf {
                rtio.release(buf);
            }
        }
        assert_eq!(
            rtio.pool().unwrap().stats().allocated,
            0,
            "seed {seed}: pool memory lost"
        );
        let _ = canceled_units;
    }
}
