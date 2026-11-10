//! A virtual bus in the image, as Zephyr's `udc_virtual` and `uhc_virtual`: the device controller,
//! `UDC_VIRTUAL`, is the device's packet entry points under the stack's lock; the host controller,
//! `UHC_VIRTUAL`, is [`host`], which is `hermes_kcore::usb::Pipes`, so the host side's class drivers from
//! `hermes_kcore::usb` drive the device's classes through it. The lock is taken a packet at a time, so the
//! device's own users get in between, and a NAK waits until something's moved or for a millisecond.
//!
//! Both ends are Hermes: it shows that they agree with each other, as Zephyr's own test path does.

use super::{MOVED, lock};
use crate::time::Timeout;
use hermes_kcore::usbd::{In, Out};

/// The device end: what the bus does to the device, a packet at a time.
pub struct Bus;

impl hermes_kcore::usbd::host::Bus for Bus {
    fn reset(&mut self) {
        lock().with_device(|device, classes| device.reset(classes));
    }

    fn address(&mut self) -> u8 {
        lock().device.as_ref().map_or(0, |device| device.address())
    }

    fn setup(&mut self, setup: [u8; 8]) {
        lock().with_device(|device, classes| device.setup(classes, setup));
    }

    fn control_in(&mut self, buffer: &mut [u8]) -> In {
        lock()
            .with_device(|device, _| device.control_in(buffer))
            .unwrap_or(In::Stall)
    }

    fn control_out(&mut self, data: &[u8]) -> Out {
        lock()
            .with_device(|device, classes| device.control_out(classes, data))
            .unwrap_or(Out::Stall)
    }

    fn in_packet(&mut self, address: u8, buffer: &mut [u8]) -> (In, bool) {
        let answer = lock().with_device(|device, classes| {
            let data1 = device.data1(address);
            (device.in_packet(classes, address, buffer), data1)
        });
        super::moved();
        answer.unwrap_or((In::Stall, false))
    }

    fn out_packet(&mut self, address: u8, data: &[u8], data1: bool) -> Out {
        let answer = lock().with_device(|device, classes| device.out_packet(classes, address, data, Some(data1)));
        super::moved();
        answer.unwrap_or(Out::Stall)
    }

    fn packet_size(&mut self, address: u8) -> Option<u16> {
        lock()
            .with_device(|device, classes| device.packet_size(classes, address))
            .flatten()
    }

    fn wait(&mut self) {
        // A class's user kicks when there's something new; the controller's own waits are for that.
        let _ = MOVED.take(Timeout::from_millis(1));
    }
}

/// The host on the virtual bus.
#[cfg(CONFIG_UHC_VIRTUAL)]
pub type Host = hermes_kcore::usbd::host::VirtualHost<Bus>;

/// The host end, `UHC_VIRTUAL`: the device's endpoints as a host's pipes, giving up on a transfer after
/// `millis` of NAKs.
#[cfg(CONFIG_UHC_VIRTUAL)]
pub fn host(millis: u64) -> Host {
    hermes_kcore::usbd::host::VirtualHost::on(Bus, millis as usize)
}
