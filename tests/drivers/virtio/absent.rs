// All the devices enabled, with nothing there: on a board's virtio transports nothing answers, or
// only something this doesn't handle, and that must be said plainly rather than hanging.

use hermes::device::{self, DeviceStatus};
use hermes::storage::{self, StorageError};
use hermes_drivers::entropy::{self, EntropyError};
use hermes_drivers::ethernet::{self, EthernetError};
use hermes_drivers::virtio::claims;

// -19 for nothing there, -95 for something that's only the old interface. Which, depends on what
// the test put on QEMU's command line, and always -19 for a type that's not there at all.
const WANTED: [(&str, i32); 3] = [("entropy0", RNG_CODE), ("virtio_blk0", -19), ("eth0", -19)];

hermes::ktest! {
    fn each_is_marked_as_failed_with_its_reason() {
        for (label, code) in WANTED {
            assert_eq!(device::get(label).unwrap().status(), DeviceStatus::Failed(code), "{label}");
        }
        assert_eq!(claims(), (0, 0));
    }

    fn using_them_reports_it_rather_than_hanging() {
        let rng = entropy::of(device::get("entropy0").unwrap()).unwrap();
        assert_eq!(rng.fill(&mut [0; 4]), Err(EntropyError::Failed));
        let net = ethernet::of(device::get("eth0").unwrap()).unwrap();
        assert_eq!(net.send(&[0; 60]), Err(EthernetError::Failed));
        assert_eq!(net.receive(&mut [0; 60]), Err(EthernetError::Failed));
        assert!(!net.link_up());
        assert_eq!(storage::virtio_disk("virtio_blk0").err(), Some(StorageError::NoDevice));
        assert_eq!(storage::virtio_disk("nonesuch").err(), Some(StorageError::NoDevice));
    }
}

hermes::ktest_main!("virtio_absent");
