//! User mode can make a system call with the direction flag set, and the kernel has to copy forwards all the same: with
//! the flag as it came, what's copied in lands below the kernel's own buffer, and what's copied out below the caller's.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::MsgQueue;
use hermes::thread::{Thread, ThreadEnd};
use hermes::time::Timeout;
use hermes::user::{self, sys};

/// More than a compiler copies without `memcpy`, and the most a queue of user mode's takes: CONFIG_USER_MSGQ_MAX_SIZE.
const SIZE: usize = 256;
type Message = [u8; SIZE];

static QUEUE: MsgQueue<Message, 4> = MsgQueue::new();
static DOMAIN: MemDomain = MemDomain::new();
static HANDLE: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

/// Ends a user thread reporting the line, unless this is so.
macro_rules! must {
    ($condition:expr) => {
        if !$condition {
            user::exit(line!() as usize);
        }
    };
}

fn message(seed: u8) -> Message {
    core::array::from_fn(|at| (at as u8).wrapping_mul(7) ^ seed)
}

/// `number` with the queue, for the message at `address`, and the flag set.
fn call_going_backwards(number: usize, address: usize) -> usize {
    let handle = HANDLE.load(SeqCst);
    let result;
    // SAFETY: as `hermes_arch_api::syscall` makes one, with the flag clear again after.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!("std", "int 0x80", "cld", inlateout("rax") number => result, in("rdi") handle, in("rsi") address, in("rdx") SIZE, in("r10") 0usize)
    };
    // SAFETY: as above.
    #[cfg(target_arch = "x86")]
    unsafe {
        asm!("std", "int 0x80", "cld", inlateout("eax") number => result, in("ecx") handle, in("edx") address, in("ebx") SIZE, in("edi") 0usize)
    };
    result
}

#[repr(C)]
struct Surrounded {
    below: Message,
    buffer: Message,
    above: Message,
}

fn copies_out() {
    let mut memory = Surrounded {
        below: message(1),
        buffer: [0; SIZE],
        above: message(3),
    };
    must!(call_going_backwards(sys::MSGQ_GET, (&raw mut memory.buffer).expose_provenance()) == 0);
    let memory = core::hint::black_box(&memory);
    must!(memory.below == message(1));
    must!(memory.above == message(3));
    must!(memory.buffer == message(2));
}

fn copies_in() {
    for seed in [4, 5, 6] {
        let message = message(seed);
        must!(call_going_backwards(sys::MSGQ_PUT, (&raw const message).expose_provenance()) == 0);
    }
}

hermes::user_thread!(COPIES_OUT, stack = 8192, domain = &DOMAIN, priority = 5, copies_out);
hermes::user_thread!(COPIES_IN, stack = 8192, domain = &DOMAIN, priority = 5, copies_in);

fn run(thread: &'static Thread) {
    if HANDLE.load(SeqCst) == 0 {
        DOMAIN.add_data(&HANDLE).unwrap();
        HANDLE.store(DOMAIN.grant_msgq(&QUEUE).unwrap(), SeqCst);
    }
    thread.start();
    thread.join();
    match thread.end() {
        Some(ThreadEnd::Exited(0)) => {}
        Some(ThreadEnd::Exited(line)) => panic!("not so in user mode: line {line}"),
        _ => panic!("the user thread faulted"),
    }
}

hermes::ktest! {
    fn what_is_copied_out_to_user_mode_is_all_in_its_buffer() {
        QUEUE.put(message(2), Timeout::NoWait).unwrap();
        run(&COPIES_OUT);
    }

    // One behind the other in the queue, so that each has one just below it.
    fn what_is_copied_in_from_user_mode_is_all_in_the_kernels() {
        run(&COPIES_IN);
        for seed in [4, 5, 6] {
            assert!(QUEUE.get(Timeout::NoWait).unwrap() == message(seed), "message {seed}");
        }
        assert!(QUEUE.get(Timeout::NoWait).is_err());
    }
}

hermes::ktest_main!("direction_syscall");
