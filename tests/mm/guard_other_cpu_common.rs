// What the tests of a change reaching another CPU share: a thread there that writes to a page as fast as
// it can, so the page is in that CPU's TLB, writable, all the time.

use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::SeqCst};
use hermes::smp::cpu_bit;
use hermes::thread::{set_current_cpu_mask, sleep};

static MEMORY: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn writes_for_ever() {
    let word = MEMORY.load(SeqCst).cast::<usize>();
    loop {
        let count = COUNT.fetch_add(1, SeqCst);
        // SAFETY: mapped by the test, until it isn't, which is the point.
        unsafe { word.write_volatile(count) };
    }
}

hermes::thread!(WRITER, stack = 8192, priority = 10, writes_for_ever);

/// Has the thread writing on CPU 1, with this one on CPU 0, and waits until it's well under way.
fn start_writing(memory: *mut u8) {
    MEMORY.store(memory, SeqCst);
    set_current_cpu_mask(cpu_bit(0));
    WRITER.set_cpu_mask(cpu_bit(1));
    WRITER.start();
    let mut waited = 0;
    while COUNT.load(SeqCst) < 1000 {
        sleep(1);
        waited += 1;
        assert!(waited < 60_000, "the writing thread isn't running");
    }
}

/// After the change: the other CPU has to have been stopped by it, at its very next write, which ends the
/// image. If it's still writing a good while later, nothing told it.
fn must_have_stopped() {
    for _ in 0..50 {
        let before = COUNT.load(SeqCst);
        sleep(100);
        if COUNT.load(SeqCst) == before {
            // Stopped, and the image is about to end. Give it the time to say so.
            sleep(60_000);
        }
    }
    hermes::println!("still here, so nothing stopped it");
}
