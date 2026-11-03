//! Starting embedded modules during boot goes through the same check: with CONFIG_MODULE_SIG_FORCE, an
//! unsigned app is left out, and a signed driver beside it still starts.
#![no_std]
#![no_main]

use hermes::loader;

hermes::ktest! {
    fn the_unsigned_app_was_not_started() {
        assert_eq!(loader::find("hello"), None);
        assert!(loader::embedded("hello").is_some(), "it's there, all the same");
    }

    fn the_signed_driver_was() {
        let driver = loader::find("soft_irq_driver").expect("the driver wasn't started");
        assert!(hermes::ipc::call("soft_irq_count", b"", &mut [0; 4]).is_ok());
        loader::unload(driver).unwrap();
    }
}

hermes::ktest_main!("autostart_unsigned");
