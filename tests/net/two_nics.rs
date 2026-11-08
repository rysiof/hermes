//! Two different controllers in one image, each on a network of its own: Intel's 82574L as `eth0` on QEMU's
//! slirp at 10.0.2.0/24, and virtio-net as `eth1` on another slirp at 10.0.3.0/24. Each gets its address from its
//! own DHCP server, and what's for each network goes out of its own interface, as the routing table of one
//! gateway an interface has decides.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr};
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(60_000);

hermes::ktest! {
    fn two_controllers_each_get_their_own_address_and_reach_their_own_gateway() {
        let intel = hermes::net::attach("eth0").unwrap();
        let virtio = hermes::net::attach("eth1").unwrap();
        assert_eq!(intel.mac(), [0x52, 0x54, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(virtio.mac(), [0x52, 0x54, 0x00, 0x00, 0x00, 0x02]);
        intel.start_dhcp().unwrap();
        virtio.start_dhcp().unwrap();
        let first = intel.wait_for_ipv4(LONG).unwrap();
        let second = virtio.wait_for_ipv4(LONG).unwrap();
        assert_eq!(first.address, Ipv4Addr::new(10, 0, 2, 15));
        assert_eq!(first.gateway, Some(Ipv4Addr::new(10, 0, 2, 2)));
        assert_eq!(second.address, Ipv4Addr::new(10, 0, 3, 15));
        assert_eq!(second.gateway, Some(Ipv4Addr::new(10, 0, 3, 2)));

        for gateway in [Ipv4Addr::new(10, 0, 2, 2), Ipv4Addr::new(10, 0, 3, 2)] {
            for length in [0, 100, 1400] {
                hermes::net::ping(IpAddr::V4(gateway), length, LONG).unwrap();
            }
        }
        // Each gateway was looked for on its own network, and only there.
        let slirp_mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        assert_eq!(intel.neighbour_v4(Ipv4Addr::new(10, 0, 2, 2)), Some(slirp_mac));
        assert_eq!(virtio.neighbour_v4(Ipv4Addr::new(10, 0, 3, 2)), Some([0x52, 0x55, 0x0a, 0x00, 0x03, 0x02]));
        assert_eq!(intel.neighbour_v4(Ipv4Addr::new(10, 0, 3, 2)), None);
        assert_eq!(virtio.neighbour_v4(Ipv4Addr::new(10, 0, 2, 2)), None);
        // The Intel one interrupted for what it got; virtio's is only looked at.
        let interrupts = |label| hermes_drivers::ethernet::of(hermes::device::get(label).unwrap()).unwrap().interrupts();
        assert!(interrupts("eth0") > 0);
        assert_eq!(interrupts("eth1"), 0);
    }
}

hermes::ktest_main!("net_two_nics");
