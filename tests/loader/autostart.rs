//! By default, modules embedded in an image just start, before main.
#![no_std]
#![no_main]

use hermes::loader;
use hermes::thread::ThreadEnd;

hermes::ktest! {
    fn an_embedded_app_started_by_itself() {
        let hello = loader::find("hello").expect("hello wasn't started");
        assert_eq!(loader::wait(hello), Some(ThreadEnd::Exited(7)));
        loader::unload(hello).unwrap();
    }

    fn an_embedded_driver_started_by_itself() {
        let driver = loader::find("soft_irq_driver").expect("the driver wasn't started");
        assert!(hermes::ipc::call("soft_irq_count", b"", &mut [0; 4]).is_ok());
        loader::unload(driver).unwrap();
    }
}

hermes::ktest_main!("autostart");
