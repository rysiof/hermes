//! A fault on a page whose entry already allows the access can only be a stale TLB entry, once. If it
//! happens again the hardware has reasons of its own, and trying for ever would hang: it's reported.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicPtr, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::irq;
use hermes::mm::paging::{self, RamStore};
use hermes::mm::{self, MapFlags};

extern crate alloc;

static DOMAIN: MemDomain = MemDomain::new();
static POINTER: UserData<AtomicPtr<u8>> = UserData::new(AtomicPtr::new(core::ptr::null_mut()));
static MEMORY: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

/// In a system call, on the domain's map, for a page of its own that's in memory, marked used.
fn in_system_call() {
    // SAFETY: only takes away the kernel's access to user pages, which is the point.
    unsafe { core::arch::asm!("li {0}, 0x40000", "csrc sstatus, {0}", out(reg) _) };
    // SAFETY: mapped, and the entry allows it. The hardware doesn't, now.
    let _ = unsafe { MEMORY.load(SeqCst).read_volatile() };
    hermes::println!("still here, so nothing stopped it");
}

fn user_entry() {
    let memory = POINTER.load(SeqCst);
    // SAFETY: the domain's own mapping.
    unsafe { memory.write_volatile(1) };
    let _ = hermes::user::thread_id();
}

hermes::user_thread!(USER, stack = 4096, domain = &DOMAIN, priority = 5, user_entry);

hermes::ktest! {
    fn breaks_the_rule() {
        paging::set_store(RamStore::new(alloc::vec![0; 8 * 4096]));
        DOMAIN.add_data(&POINTER).unwrap();
        let flags = MapFlags::RW.union(MapFlags::USER);
        let memory = mm::map_anon_for(DOMAIN.id(), 4096, flags).unwrap();
        MEMORY.store(memory, SeqCst);
        POINTER.store(memory, SeqCst);
        irq::set_syscall_test_hook(Some(in_system_call));
        USER.start();
        USER.join();
    }
}

hermes::ktest_main!("refuse");
