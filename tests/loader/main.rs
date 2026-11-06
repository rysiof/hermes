//! Loading apps, services and drivers from memory, and what happens when they misbehave.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::loader::{self, Kind, LoadError, UnloadError};
use hermes::thread::{ThreadEnd, sleep};
use hermes::{ipc, irq, mem, user};

const ENFORCED: bool = !hermes_config::ARCH_POSIX;

fn image(name: &str) -> &'static [u8] {
    loader::embedded(name).expect("the module isn't embedded in this image")
}

fn no_leak(body: impl FnOnce()) {
    // Memory that stays allocated on purpose, on first use, isn't a leak.
    let before = mem::stats();
    body();
    let after = mem::stats();
    assert_eq!(after.allocations, before.allocations, "allocations leaked");
    assert_eq!(after.free_bytes, before.free_bytes, "bytes leaked");
    mem::check().unwrap();
}

fn run_to_end(name: &str) -> ThreadEnd {
    let module = loader::load(image(name)).unwrap();
    let end = loader::wait(module).unwrap();
    loader::unload(module).unwrap();
    end
}

hermes::ktest! {
    fn the_manifest_says_what_a_module_is() {
        let module = loader::load(image("calculator")).unwrap();
        let (kind, base, span) = loader::info(module).unwrap();
        assert_eq!(kind, Kind::Service);
        assert!(base != 0 && span != 0);
        assert_eq!(loader::find("calculator"), Some(module));
        loader::unload(module).unwrap();
        assert_eq!(loader::find("calculator"), None);
    }

    fn a_manifest_cannot_ask_for_more_urgency_than_configured() {
        // It asks for 12, and main is 16, so if that counted it would have finished by now.
        let module = loader::load(image("hello")).unwrap();
        assert_eq!(loader::end_of(module), None);
        assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(7)));
        loader::unload(module).unwrap();
    }

    fn an_app_runs_to_its_exit_code() {
        no_leak(|| assert_eq!(run_to_end("hello"), ThreadEnd::Exited(7)));
    }

    fn relocations_data_and_dynamic_memory_all_work_in_a_module() {
        no_leak(|| assert_eq!(run_to_end("layout"), ThreadEnd::Exited(0)));
    }

    fn futexes_and_the_fast_mutex_work_in_a_modules_own_memory() {
        no_leak(|| assert_eq!(run_to_end("uses_futex"), ThreadEnd::Exited(0)));
    }

    fn a_module_panic_ends_only_the_module() {
        no_leak(|| assert_eq!(run_to_end("guest_panics"), ThreadEnd::Exited(user::EXIT_PANIC)));
    }

    fn a_module_runs_from_a_copy_anywhere_in_memory_that_may_then_go_away() {
        no_leak(|| {
            let original = image("hello");
            let mut copy: Vec<u8> = Vec::with_capacity(original.len() + 3);
            // Deliberately not aligned as it was in the image.
            copy.extend_from_slice(&[0xee; 3]);
            copy.extend_from_slice(original);
            let module = loader::load(&copy[3..]).unwrap();
            copy.fill(0xff);
            drop(copy);
            assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(7)));
            loader::unload(module).unwrap();
        });
    }

    fn two_instances_of_a_module_do_not_share_memory() {
        no_leak(|| {
            let first = loader::load(image("layout")).unwrap();
            let second = loader::load(image("layout")).unwrap();
            assert_ne!(loader::info(first).unwrap().1, loader::info(second).unwrap().1);
            // Each changes its own statics and checks them, so sharing would fail one.
            assert_eq!(loader::wait(first), Some(ThreadEnd::Exited(0)));
            assert_eq!(loader::wait(second), Some(ThreadEnd::Exited(0)));
            loader::unload(first).unwrap();
            loader::unload(second).unwrap();
        });
    }

    fn loading_again_and_again_leaks_nothing() {
        no_leak(|| {
            for _ in 0..25 {
                assert_eq!(run_to_end("hello"), ThreadEnd::Exited(7));
            }
            for _ in 0..5 {
                let module = loader::load(image("soft_irq_driver")).unwrap();
                loader::unload(module).unwrap();
            }
        });
    }

    fn a_wild_read_ends_the_module_and_nothing_else() {
        if ENFORCED {
            no_leak(|| {
                let end = run_to_end("wild_read");
                assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
                assert_eq!(run_to_end("hello"), ThreadEnd::Exited(7));
            });
        }
    }

    fn overflowing_a_loaded_stack_ends_the_module_with_memory_around_it_intact() {
        if ENFORCED {
            no_leak(|| {
                let end = run_to_end("overflow");
                assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
            });
        }
    }

    fn a_module_that_never_stops_can_still_be_unloaded() {
        no_leak(|| {
            let module = loader::load(image("spin")).unwrap();
            sleep(5);
            assert_eq!(loader::end_of(module), None);
            loader::unload(module).unwrap();
        });
    }

    fn a_service_answers_a_client_in_another_domain() {
        no_leak(|| {
            let service = loader::load(image("calculator")).unwrap();
            let client = loader::load(image("calculator_client")).unwrap();
            assert_eq!(loader::wait(client), Some(ThreadEnd::Exited(0)));
            loader::unload(client).unwrap();
            loader::unload(service).unwrap();
        });
    }

    fn kernel_code_can_call_a_service_too() {
        no_leak(|| {
            let service = loader::load(image("calculator")).unwrap();
            while ipc::call("calculator", &[0; 8], &mut [0; 8]) == Err(user::Error::NotFound) {
                sleep(1);
            }
            let mut request = [0u8; 8];
            request[0..4].copy_from_slice(&6u32.to_le_bytes());
            request[4..8].copy_from_slice(&7u32.to_le_bytes());
            let mut reply = [0u8; 8];
            assert_eq!(ipc::call("calculator", &request, &mut reply), Ok(8));
            assert_eq!(u32::from_le_bytes(reply[4..8].try_into().unwrap()), 42);
            assert_eq!(ipc::call("calculator", &[0; 8192], &mut reply), Err(user::Error::TooBig));
            loader::unload(service).unwrap();
            assert_eq!(ipc::call("calculator", &request, &mut reply), Err(user::Error::NotFound));
        });
    }

    fn a_service_dying_mid_request_fails_its_caller_rather_than_hanging_it() {
        no_leak(|| {
            let service = loader::load(image("fragile")).unwrap();
            while ipc::call("fragile", b"1", &mut [0; 4]) == Err(user::Error::NotFound) {
                sleep(1);
            }
            assert_eq!(ipc::call("fragile", b"2", &mut [0; 4]), Ok(2));
            assert_eq!(ipc::call("fragile", b"3", &mut [0; 4]), Err(user::Error::ServiceGone));
            assert_eq!(loader::wait(service), Some(ThreadEnd::Exited(user::EXIT_PANIC)));
            // Its name is free again once it's unloaded.
            loader::unload(service).unwrap();
            assert_eq!(ipc::call("fragile", b"4", &mut [0; 4]), Err(user::Error::NotFound));
        });
    }

    fn a_driver_shares_an_interrupt_and_offers_a_service() {
        no_leak(|| {
            let module = loader::load(image("soft_irq_driver")).unwrap();
            assert_eq!(loader::info(module).unwrap().0, Kind::Driver);
            let count = || {
                let mut reply = [0u8; 4];
                ipc::call("soft_irq_count", b"", &mut reply).unwrap();
                u32::from_le_bytes(reply)
            };
            // Its init raised one, which may be through by now, or arrive any moment.
            sleep(2);
            let before = count();
            assert!(before >= 1);
            irq::raise_soft();
            sleep(2);
            assert_eq!(count(), before + 1);
            loader::unload(module).unwrap();
            // Its handler and service have both gone with it.
            assert!(ipc::call("soft_irq_count", b"", &mut [0; 4]).is_err());
            assert_eq!(irq::connect(irq::SOFT_LINE, 1, || {}).map(|_| ()), Ok(()));
            irq::disconnect(irq::SOFT_LINE);
        });
    }

    fn a_user_module_can_call_a_driver_service() {
        no_leak(|| {
            let driver = loader::load(image("soft_irq_driver")).unwrap();
            sleep(2);
            assert_eq!(run_to_end("driver_client"), ThreadEnd::Exited(0));
            loader::unload(driver).unwrap();
        });
    }

    fn a_driver_that_leaves_a_handler_behind_cannot_be_unloaded() {
        let module = loader::load(image("sloppy_driver")).unwrap();
        assert_eq!(loader::unload(module), Err(UnloadError::StillInUse));
        assert!(loader::find("sloppy_driver").is_some());
        // Tidying up on its behalf lets it go.
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(loader::unload(module), Ok(()));
    }

    fn a_driver_refusing_to_start_leaves_no_trace() {
        no_leak(|| {
            assert_eq!(loader::load(image("failing_driver")), Err(LoadError::DriverInit(42)));
            assert!(loader::find("failing_driver").is_none());
        });
    }

    fn garbage_is_refused_and_leaks_nothing() {
        no_leak(|| {
            assert!(matches!(loader::load(&[]), Err(LoadError::Image(_))));
            assert!(matches!(loader::load(b"not a module"), Err(LoadError::Image(_))));
            assert!(matches!(loader::load(&[0x7f; 4096]), Err(LoadError::Image(_))));
            let good = image("hello");
            assert!(matches!(loader::load(&good[..40]), Err(LoadError::Image(_))));
            let mut bad: Vec<u8> = Vec::from(good);
            bad[18] ^= 0xff;
            assert!(matches!(loader::load(&bad), Err(LoadError::Image(_))));
        });
    }

    fn a_corrupted_module_is_refused_or_harmless_but_never_takes_the_kernel_down() {
        // On the simulator there's nothing to stop what a corrupted module then does.
        if !ENFORCED {
            return;
        }
        no_leak(|| {
            let good = image("hello");
            let mut state = 0x1234_5678_u32;
            for _ in 0..40 {
                let mut bad: Vec<u8> = Vec::from(good);
                for _ in 0..4 {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    let at = state as usize % bad.len().min(4096);
                    bad[at] = (state >> 8) as u8;
                }
                if let Ok(module) = loader::load(&bad) {
                    // Whether it faults, finishes or spins, it's still only user mode.
                    sleep(1);
                    loader::unload(module).unwrap();
                }
            }
        });
    }

    fn running_out_of_memory_is_an_error() {
        no_leak(|| {
            let mut held = Vec::new();
            let block = mem::stats().largest_free / 2;
            while let Ok(memory) = mem::alloc(block.max(1 << 16), 16) {
                held.push(memory);
                if mem::stats().largest_free < (1 << 16) {
                    break;
                }
            }
            let result = loop {
                match loader::load(image("hello")) {
                    Ok(module) => {
                        loader::wait(module);
                        loader::unload(module).unwrap();
                        match mem::alloc(4096, 16) {
                            Ok(memory) => held.push(memory),
                            Err(_) => break Err(LoadError::NoResources),
                        }
                    }
                    Err(error) => break Err(error),
                }
            };
            assert_eq!(result, Err::<(), _>(LoadError::NoResources));
            for memory in held {
                // SAFETY: allocated above, and not used.
                unsafe { mem::free(memory) };
            }
        });
    }
}

hermes::ktest_main!("loader");
