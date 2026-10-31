//! A store that touches paged memory could never finish, as what it wants is behind what it's doing.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicPtr, Ordering::SeqCst};
use hermes::mm::paging::{self, PageStore, StoreError};
use hermes::mm::{self, MapFlags};

static OTHER: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());

struct Reentrant;

impl PageStore for Reentrant {
    fn slots(&self) -> usize {
        8
    }
    fn read(&mut self, _slot: usize, _page: &mut [u8]) -> Result<(), StoreError> {
        Ok(())
    }
    fn write(&mut self, _slot: usize, _page: &[u8]) -> Result<(), StoreError> {
        // SAFETY: mapped: it just can't be got in, which is the point.
        let _ = unsafe { OTHER.load(SeqCst).read_volatile() };
        Ok(())
    }
}

hermes::ktest! {
    fn breaks_the_rule() {
        paging::set_store(Reentrant);
        let memory = mm::map_anon(4096, MapFlags::RW).unwrap();
        OTHER.store(mm::map_anon(4096, MapFlags::RW).unwrap(), SeqCst);
        // SAFETY: mapped.
        unsafe { memory.write_volatile(1) };
        paging::page_out(memory, 4096).unwrap();
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("refuse");
