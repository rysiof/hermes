//! Buffers shared with interrupt handlers, with a `SpinLock` doing the masking, for real: producers
//! on a thread are interrupted partway through, by a handler that's producing too. What's being
//! compared is what comes out against what the handler and the threads each counted going in.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, until};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::buf::pbuf::{Mode, MpscPbuf, Reservation, SpscPbuf};
use hermes::buf::ring_buffer::{ItemRing, RingBuffer};
use hermes::irq;
use hermes::sync::SpinLock;
use hermes::thread::{sleep, yield_now};
use hermes::time::{millis_to_ticks, now};

workers!(P5 5, P20 20);

mod bytes {
    use super::*;
    pub static RING: SpinLock<RingBuffer<64>> = SpinLock::new(RingBuffer::new());
    pub static FROM_HANDLER: AtomicU32 = AtomicU32::new(0);
    pub static RECEIVED: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    // Each byte is the number of the byte in its stream, so one lost or torn shows up at the end.
    fn a_ring_takes_bytes_from_a_handler_for_a_thread() {
        use bytes::*;
        const TOTAL: u32 = 400;
        fn on_interrupt() {
            let sent = FROM_HANDLER.load(SeqCst);
            if sent < TOTAL && RING.lock().put(&[sent as u8]) == 1 {
                FROM_HANDLER.store(sent + 1, SeqCst);
            }
        }
        P5.run(|| {
            let mut expected = 0u32;
            while expected < TOTAL {
                let mut out = [0; 7];
                let count = RING.lock().get(&mut out);
                for byte in &out[..count] {
                    assert_eq!(*byte, expected as u8);
                    expected += 1;
                }
                if count == 0 {
                    sleep(1);
                }
            }
            RECEIVED.store(expected, SeqCst);
        });
        irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
        let start = now();
        while RECEIVED.load(SeqCst) < TOTAL {
            assert!(now() - start < millis_to_ticks(10_000));
            irq::raise_soft();
            yield_now();
            if FROM_HANDLER.load(SeqCst).is_multiple_of(16) {
                sleep(1);
            }
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(FROM_HANDLER.load(SeqCst), TOTAL);
        assert!(RING.lock().is_empty());
    }
}

mod claims {
    use super::*;
    pub static RING: SpinLock<RingBuffer<16>> = SpinLock::new(RingBuffer::new());
}

hermes::ktest! {
    fn a_ring_can_be_worked_on_in_place() {
        use claims::*;
        let mut ring = RING.lock();
        let claimed = ring.put_claim(8);
        claimed.copy_from_slice(&[9; 8]);
        ring.put_finish(5).unwrap();
        drop(ring);
        in_interrupt(|| {
            let mut ring = RING.lock();
            assert_eq!(ring.get_claim(16), [9; 5]);
            ring.get_finish(5).unwrap();
        });
        assert!(RING.lock().is_empty());
    }
}

mod items {
    use super::*;
    pub static RING: SpinLock<ItemRing<32>> = SpinLock::new(ItemRing::new());
}

hermes::ktest! {
    fn records_cross_from_a_handler() {
        use items::*;
        in_interrupt(|| RING.lock().put(1, 2, &[3, 4, 5]).unwrap());
        in_interrupt(|| RING.lock().put(6, 7, &[]).unwrap());
        let mut ring = RING.lock();
        let mut out = [0; 4];
        let item = ring.get(&mut out).unwrap();
        assert_eq!((item.kind, item.value, item.words), (1, 2, 3));
        assert_eq!(out[..3], [3, 4, 5]);
        let item = ring.get(&mut out).unwrap();
        assert_eq!((item.kind, item.value, item.words), (6, 7, 0));
    }
}

mod packets {
    use super::*;
    pub static BUFFER: SpinLock<MpscPbuf<256>> = SpinLock::new(MpscPbuf::new(Mode::DropNewest));
    pub static NEXT_FROM_HANDLER: AtomicU32 = AtomicU32::new(0);
    pub static NEXT_FROM_LOW: AtomicU32 = AtomicU32::new(0);
    pub static SEEN_FROM_HANDLER: AtomicU32 = AtomicU32::new(0);
    pub static SEEN_FROM_LOW: AtomicU32 = AtomicU32::new(0);

    pub const FROM_HANDLER: u8 = 1;
    pub const FROM_LOW: u8 = 2;

    /// A packet says who sent it, and its number, in its length and its contents.
    pub fn fill(payload: &mut [u8], source: u8, number: u32) {
        payload[0] = source;
        payload[1..5].copy_from_slice(&number.to_le_bytes());
        for byte in &mut payload[5..] {
            *byte = number as u8;
        }
    }
}

hermes::ktest! {
    // A thread holds a reservation with nothing masked, as it fills it in, and the handler that runs
    // meanwhile has its own. The consumer sees each source's in order, none torn.
    fn packets_from_a_thread_and_a_handler_keep_their_order() {
        use packets::*;
        const EACH: u32 = 300;
        fn on_interrupt() {
            let number = NEXT_FROM_HANDLER.load(SeqCst);
            if number < EACH {
                let len = 5 + number as usize % 11;
                let reservation = BUFFER.lock().reserve(len);
                if let Ok(reservation) = reservation {
                    let mut buffer = BUFFER.lock();
                    fill(buffer.payload(&reservation), FROM_HANDLER, number);
                    buffer.commit(reservation);
                    NEXT_FROM_HANDLER.store(number + 1, SeqCst);
                }
            }
        }
        // The consumer.
        P5.run(|| {
            let mut out = [0; 32];
            loop {
                let got = BUFFER.lock().read_into(&mut out).unwrap();
                let Some(len) = got else {
                    if SEEN_FROM_HANDLER.load(SeqCst) == EACH && SEEN_FROM_LOW.load(SeqCst) == EACH {
                        return;
                    }
                    sleep(1);
                    continue;
                };
                let number = u32::from_le_bytes([out[1], out[2], out[3], out[4]]);
                let seen = if out[0] == FROM_HANDLER { &SEEN_FROM_HANDLER } else { &SEEN_FROM_LOW };
                assert_eq!(number, seen.load(SeqCst));
                assert_eq!(len, 5 + number as usize % 11);
                assert!(out[5..len].iter().all(|byte| *byte == number as u8));
                seen.store(number + 1, SeqCst);
            }
        });
        // The slower producer, which is interrupted for real, inside its reservation.
        P20.run(|| {
            while NEXT_FROM_LOW.load(SeqCst) < EACH {
                let number = NEXT_FROM_LOW.load(SeqCst);
                let reservation: Result<Reservation, _> = BUFFER.lock().reserve(5 + number as usize % 11);
                let Ok(reservation) = reservation else {
                    sleep(1);
                    continue;
                };
                // Time for an interrupt, with nothing masked.
                irq::raise_soft();
                // And for the consumer, who has to leave this one until it's done, with all behind it.
                if number % 16 == 0 {
                    sleep(2);
                }
                let mut buffer = BUFFER.lock();
                fill(buffer.payload(&reservation), FROM_LOW, number);
                buffer.commit(reservation);
                NEXT_FROM_LOW.store(number + 1, SeqCst);
            }
        });
        irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
        until(|| {
            irq::raise_soft();
            P5.is_finished() && P20.is_finished()
        });
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(SEEN_FROM_HANDLER.load(SeqCst), EACH);
        assert_eq!(SEEN_FROM_LOW.load(SeqCst), EACH);
    }
}

mod single {
    use super::*;
    pub static BUFFER: SpinLock<SpscPbuf<128>> = SpinLock::new(SpscPbuf::new());
    pub static SENT: AtomicU32 = AtomicU32::new(0);
}

hermes::ktest! {
    fn a_single_producer_handler_to_a_thread() {
        use single::*;
        const TOTAL: u32 = 200;
        fn on_interrupt() {
            let number = SENT.load(SeqCst);
            if number < TOTAL && BUFFER.lock().write(&number.to_le_bytes()).is_ok() {
                SENT.store(number + 1, SeqCst);
            }
        }
        irq::connect(irq::SOFT_LINE, 1, on_interrupt).unwrap();
        let mut expected = 0;
        let start = now();
        while expected < TOTAL {
            assert!(now() - start < millis_to_ticks(10_000));
            irq::raise_soft();
            let claim = BUFFER.lock().claim();
            if let Some(claim) = claim {
                let mut buffer = BUFFER.lock();
                assert_eq!(buffer.read(&claim), expected.to_le_bytes());
                buffer.free(claim).unwrap();
                expected += 1;
            } else {
                sleep(1);
            }
        }
        irq::disconnect(irq::SOFT_LINE);
    }
}

hermes::ktest_main!("buf");
