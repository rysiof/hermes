//! A tour of the kernel's ways for threads to work together, as a pipeline. A periodic timer sets
//! the pace, and each reading goes through every kind of object on its way:
//!
//!     main --msgq--> scaler --pipe--> framer --fifo--> courier --mailbox--> sink --condvar--> main
//!
//! The scaler reads its factor through a read-write lock, which main changes halfway through. The
//! framer takes its frames from a free list, a lifo, which the courier puts them back on. They all
//! meet at a barrier first, the sink sets an event bit for each reading, and each stage gives a
//! semaphore when it's done.
//!
//! One reading is in the pipeline at a time, and each stage prints before it passes it on, so what
//! comes out is the same every time, even with several CPUs.
//!
//!     bazel run //samples/synchronization:synchronization_qemu_riscv64
#![no_std]
#![no_main]

use hermes::sync::{
    Barrier, CondVar, Event, Fifo, Item, ItemCell, Lifo, Locked, Mailbox, MsgQueue, Pipe, RwLock, Semaphore, Timer,
};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const READINGS: u32 = 4;
const STAGES: u32 = 4;
const THREAD_STACK: usize = if hermes_config::SMALL_RAM { 1024 } else { 2048 };

#[derive(Clone, Copy)]
struct Reading {
    number: u32,
    value: u32,
}

impl Reading {
    const EMPTY: Self = Self { number: 0, value: 0 };

    fn to_bytes(self) -> [u8; 8] {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&self.number.to_le_bytes());
        bytes[4..].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    fn from_bytes(bytes: [u8; 8]) -> Self {
        let (number, value) = bytes.split_at(4);
        Self {
            number: u32::from_le_bytes(number.try_into().unwrap()),
            value: u32::from_le_bytes(value.try_into().unwrap()),
        }
    }
}

#[derive(Default)]
struct Totals {
    delivered: u32,
    sum: u32,
}

static MEETING: Barrier = Barrier::new(STAGES + 1);
static TICK: Timer = Timer::new(None);
static INBOX: MsgQueue<Reading, 4> = MsgQueue::new();
static SCALE: RwLock<u32> = RwLock::new(10);
static BYTES: Pipe<32> = Pipe::new();
static FRAMES: [ItemCell<Reading>; 2] = [const { ItemCell::new(Reading::EMPTY) }; 2];
static FREE: Lifo<Reading> = Lifo::new();
static FILLED: Fifo<Reading> = Fifo::new();
static POST: Mailbox<0> = Mailbox::new();
static TOTALS: Locked<Totals> = Locked::new(Totals { delivered: 0, sum: 0 });
static DELIVERED: CondVar = CondVar::new();
static ARRIVED: Event = Event::new();
static FINISHED: Semaphore = Semaphore::new(0, STAGES);

/// A pipe is a stream, so a read can come back with less than was written at once.
fn read_exact(out: &mut [u8]) {
    let mut got = 0;
    while got < out.len() {
        got += BYTES.read(&mut out[got..], Timeout::Forever).unwrap();
    }
}

fn scaler() {
    MEETING.wait(Timeout::Forever).unwrap();
    for _ in 0..READINGS {
        let reading = INBOX.get(Timeout::Forever).unwrap();
        let scale = *SCALE.read(Timeout::Forever).unwrap();
        let scaled = Reading {
            value: reading.value * scale,
            ..reading
        };
        println!(
            "scaler: reading {} = {}, x{} = {}, into the pipe",
            reading.number, reading.value, scale, scaled.value
        );
        BYTES.write(&scaled.to_bytes(), Timeout::Forever).unwrap();
    }
    FINISHED.give();
}

fn framer() {
    MEETING.wait(Timeout::Forever).unwrap();
    for _ in 0..READINGS {
        let mut bytes = [0; 8];
        read_exact(&mut bytes);
        let frame = FREE.get(Timeout::Forever).unwrap();
        frame.value = Reading::from_bytes(bytes);
        println!(
            "framer: {} bytes out of the pipe, reading {}, onto the fifo",
            bytes.len(),
            frame.value.number
        );
        FILLED.put(frame);
    }
    FINISHED.give();
}

fn courier() {
    MEETING.wait(Timeout::Forever).unwrap();
    for _ in 0..READINGS {
        let frame: &'static mut Item<Reading> = FILLED.get(Timeout::Forever).unwrap();
        let reading = frame.value;
        FREE.put(frame);
        println!("courier: reading {} off the fifo, into the mailbox", reading.number);
        POST.send(reading.number, &reading.value.to_le_bytes(), None, Timeout::Forever)
            .unwrap();
    }
    FINISHED.give();
}

fn sink() {
    MEETING.wait(Timeout::Forever).unwrap();
    for _ in 0..READINGS {
        let mut bytes = [0; 4];
        let got = POST.recv(None, &mut bytes, 0, Timeout::Forever).unwrap();
        let from_courier = Some(got.envelope.sender) == COURIER.id();
        let number = got.envelope.info;
        let value = u32::from_le_bytes(bytes);
        println!(
            "sink: reading {} = {} from the mailbox, {} bytes, sent by the {}",
            number,
            value,
            got.copied,
            if from_courier { "courier" } else { "wrong thread" }
        );
        ARRIVED.post(1 << number);
        let mut totals = TOTALS.lock(Timeout::Forever).unwrap();
        totals.delivered += 1;
        totals.sum += value;
        DELIVERED.notify_all();
    }
    FINISHED.give();
}

hermes::thread!(SCALER, stack = THREAD_STACK, priority = 10, scaler);
hermes::thread!(FRAMER, stack = THREAD_STACK, priority = 10, framer);
hermes::thread!(COURIER, stack = THREAD_STACK, priority = 10, courier);
hermes::thread!(SINK, stack = THREAD_STACK, priority = 10, sink);

fn entry() {
    println!(
        "Hermes synchronization sample, {} readings through {} stages",
        READINGS, STAGES
    );
    for cell in &FRAMES {
        FREE.put(cell.take().unwrap());
    }
    for stage in [&SCALER, &FRAMER, &COURIER, &SINK] {
        stage.start();
    }
    MEETING.wait(Timeout::Forever).unwrap();
    println!("barrier: main and {} stages have met", STAGES);

    TICK.start(20, 20).unwrap();
    for number in 1..=READINGS {
        // It may have expired more than once if a reading took long, but it's one reading a tick.
        TICK.wait(Timeout::Forever).unwrap();
        println!("timer: tick {}", number);
        let reading = Reading {
            number,
            value: number * 7,
        };
        println!("msgq: main puts reading {} = {}", number, reading.value);
        INBOX.put(reading, Timeout::Forever).unwrap();

        let mut totals = TOTALS.lock(Timeout::Forever).unwrap();
        while totals.delivered < number {
            DELIVERED.wait_locked(&mut totals, Timeout::Forever).unwrap();
        }
        println!(
            "condvar: main sees {} delivered, {} in all",
            totals.delivered, totals.sum
        );
        drop(totals);

        if number == READINGS / 2 {
            *SCALE.write(Timeout::Forever).unwrap() = 100;
            println!("rwlock: main changes the scale to 100");
        }
    }
    TICK.stop();

    let all = ((1 << READINGS) - 1) << 1;
    let bits = ARRIVED.wait_all(all, Timeout::Forever).unwrap();
    println!("event: bits {:#x}, every reading arrived", bits);
    for _ in 0..STAGES {
        FINISHED.take(Timeout::Forever).unwrap();
    }
    println!("semaphore: all {} stages have finished", STAGES);
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
