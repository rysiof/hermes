//! DFU 1.1's state machine against the virtual host, as dfu-util drives it, and every request out of turn.

use super::*;
use crate::usb::desc::{CONFIGURATION, STRING};
use crate::usb::request_type::{CLASS, IN as TO_HOST, INTERFACE as TO_INTERFACE};
use crate::usb::{Pipes, Speed, UsbError};
use crate::usbd::host::{DirectHost, VirtualHost};
use crate::usbd::{Device, Identity};

/// Two images in RAM; the second refuses to finish unless it starts with "OK".
struct Ram {
    data: [[u8; 4096]; 2],
    lengths: [usize; 2],
    begun: usize,
    finished: usize,
}

impl Images for Ram {
    fn count(&self) -> usize {
        2
    }
    fn name(&self, image: usize) -> &str {
        ["slot0", "checked"][image]
    }
    fn begin(&mut self, image: usize) -> Result<(), Status> {
        self.begun += 1;
        self.lengths[image] = 0;
        Ok(())
    }
    fn write(&mut self, image: usize, offset: usize, data: &[u8]) -> Result<(), Status> {
        if offset + data.len() > 4096 {
            return Err(Status::Address);
        }
        self.data[image][offset..offset + data.len()].copy_from_slice(data);
        self.lengths[image] = offset + data.len();
        Ok(())
    }
    fn finish(&mut self, image: usize) -> Result<(), Status> {
        if image == 1 && !self.data[1].starts_with(b"OK") {
            return Err(Status::Verify);
        }
        self.finished += 1;
        Ok(())
    }
    fn read(&mut self, image: usize, offset: usize, out: &mut [u8]) -> Result<usize, Status> {
        let length = self.lengths[image].saturating_sub(offset).min(out.len());
        out[..length].copy_from_slice(&self.data[image][offset..offset + length]);
        Ok(length)
    }
}

type Class0 = Dfu<Ram>;

fn ram() -> Ram {
    Ram {
        data: [[0; 4096]; 2],
        lengths: [0; 2],
        begun: 0,
        finished: 0,
    }
}

struct Bench {
    device: Device,
    dfu: Class0,
}

impl Bench {
    fn new(dfu_mode: bool, config: Config) -> Self {
        let mut dfu = Dfu::new(ram(), config, dfu_mode);
        let device = Device::new(Identity::zephyr(4, "DFU"), Speed::High, &mut [&mut dfu]).unwrap();
        let mut bench = Self { device, dfu };
        bench.host(|host| {
            host.attach(2).unwrap();
            host.configure(1).unwrap();
        });
        bench
    }

    fn dfu_mode() -> Self {
        Self::new(true, Config::zephyr())
    }

    fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut classes: [&mut dyn super::Class; 1] = [&mut self.dfu];
        let mut host = VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 3);
        f(&mut host)
    }

    fn out(&mut self, request: u8, value: u16, data: &[u8]) -> Result<(), UsbError> {
        self.host(|host| {
            host.control_out(
                Setup::new(CLASS | TO_INTERFACE, request, value, 0, data.len() as u16),
                data,
            )
        })
    }

    fn input(&mut self, request: u8, value: u16, length: u16) -> Result<([u8; 512], usize), UsbError> {
        self.host(|host| {
            let mut buffer = [0u8; 512];
            let got = host.control_in(
                Setup::new(TO_HOST | CLASS | TO_INTERFACE, request, value, 0, length),
                &mut buffer,
            )?;
            Ok((buffer, got))
        })
    }

    /// DFU_GETSTATUS: bStatus and bState.
    fn status(&mut self) -> (u8, u8) {
        let (reply, got) = self.input(GETSTATUS, 0, 6).unwrap();
        assert_eq!(got, 6);
        (reply[0], reply[4])
    }

    fn state(&mut self) -> u8 {
        let (reply, got) = self.input(GETSTATE, 0, 1).unwrap();
        assert_eq!(got, 1);
        reply[0]
    }

    /// A whole download as dfu-util does it: each block, then the status until it's idle, then the empty one.
    fn download(&mut self, image: &[u8], block_size: usize) -> (u8, u8) {
        for (number, block) in image.chunks(block_size).enumerate() {
            self.out(DNLOAD, number as u16, block).unwrap();
            assert_eq!(self.status(), (0, State::DnloadIdle as u8));
        }
        let blocks = image.len().div_ceil(block_size);
        self.out(DNLOAD, blocks as u16, &[]).unwrap();
        self.status()
    }
}

#[test]
fn the_descriptors_say_dfu_mode_with_a_setting_for_each_image() {
    let mut bench = Bench::dfu_mode();
    bench.host(|host| {
        let mut config = [0u8; 128];
        let length = host
            .control_in(Setup::get_descriptor(CONFIGURATION, 0, 0, 128), &mut config)
            .unwrap();
        // Two settings of interface 0, then the functional descriptor.
        assert_eq!(&config[9..18], &[9, 4, 0, 0, 0, 0xfe, 1, 2, config[17]]);
        assert_eq!(&config[18..27], &[9, 4, 0, 1, 0, 0xfe, 1, 2, config[26]]);
        assert_eq!(
            &config[27..36],
            &[9, FUNCTIONAL, 0x07, 0xe8, 0x03, 0x00, 0x02, 0x10, 0x01]
        );
        assert_eq!(length, 36);
        let mut name = [0u8; 32];
        let got = host
            .control_in(Setup::get_descriptor(STRING, config[26], 0x0409, 32), &mut name)
            .unwrap();
        let text: [u8; 7] = core::array::from_fn(|i| name[2 + 2 * i]);
        assert_eq!((got, &text), (16, b"checked"));
    });
}

#[test]
fn a_download_in_blocks_then_an_upload_of_what_came() {
    let mut bench = Bench::dfu_mode();
    assert_eq!(bench.status(), (0, State::DfuIdle as u8));
    let image: [u8; 1300] = core::array::from_fn(|i| (i * 7) as u8);
    // The last DFU_GETSTATUS manifests it, and a tolerant device is idle again.
    assert_eq!(bench.download(&image, 512), (0, State::DfuIdle as u8));
    assert_eq!(&bench.dfu.images().data[0][..1300], &image[..]);
    assert_eq!(bench.dfu.images().finished, 1);
    assert_eq!(bench.dfu.counts().bytes_written, 1300);
    // Back up, in blocks of 512 until a short one.
    let mut back = [0u8; 2048];
    let mut total = 0;
    for number in 0.. {
        let (block, got) = bench.input(UPLOAD, number, 512).unwrap();
        back[total..total + got].copy_from_slice(&block[..got]);
        total += got;
        if got < 512 {
            break;
        }
        assert_eq!(bench.state(), State::UploadIdle as u8);
    }
    assert_eq!(&back[..total], &image[..]);
    assert_eq!(bench.state(), State::DfuIdle as u8);
}

#[test]
fn the_setting_chooses_the_image_and_a_failed_finish_is_an_error_until_cleared() {
    let mut bench = Bench::dfu_mode();
    bench
        .host(|host| host.control_out(Setup::new(TO_INTERFACE, 11, 1, 0, 0), &[]))
        .unwrap();
    assert_eq!(
        bench.download(b"no good", 512),
        (Status::Verify as u8, State::Error as u8)
    );
    // Nothing but DFU_CLRSTATUS leaves dfuERROR.
    assert_eq!(bench.out(DNLOAD, 0, b"OK"), Err(UsbError::Stall));
    assert_eq!(bench.out(ABORT, 0, &[]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (Status::StalledPacket as u8, State::Error as u8));
    bench.out(CLRSTATUS, 0, &[]).unwrap();
    assert_eq!(bench.status(), (0, State::DfuIdle as u8));
    assert_eq!(bench.download(b"OK then", 512), (0, State::DfuIdle as u8));
    assert_eq!(&bench.dfu.images().data[1][..7], b"OK then");
}

#[test]
fn blocks_out_of_order_are_refused() {
    let mut bench = Bench::dfu_mode();
    // A download starts at block 0.
    assert_eq!(bench.out(DNLOAD, 1, &[1; 16]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (Status::Address as u8, State::Error as u8));
    bench.out(CLRSTATUS, 0, &[]).unwrap();
    bench.out(DNLOAD, 0, &[1; 16]).unwrap();
    assert_eq!(bench.status().1, State::DnloadIdle as u8);
    // Block 1 again after block 0: fine. Block 1 skipped: not.
    assert_eq!(bench.out(DNLOAD, 2, &[2; 16]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (Status::Address as u8, State::Error as u8));
    assert_eq!(bench.dfu.counts().blocks_written, 1);
    // Upload's blocks too.
    bench.out(CLRSTATUS, 0, &[]).unwrap();
    bench.input(UPLOAD, 0, 8).unwrap();
    assert_eq!(bench.input(UPLOAD, 3, 8), Err(UsbError::Stall));
    assert_eq!(bench.status().0, Status::Address as u8);
}

#[test]
fn a_block_longer_than_w_transfer_size_is_refused() {
    let mut bench = Bench::new(
        true,
        Config {
            transfer_size: 64,
            ..Config::zephyr()
        },
    );
    assert_eq!(bench.out(DNLOAD, 0, &[0; 65]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (Status::StalledPacket as u8, State::Error as u8));
    bench.out(CLRSTATUS, 0, &[]).unwrap();
    assert_eq!(bench.input(UPLOAD, 0, 65), Err(UsbError::Stall));
    bench.out(CLRSTATUS, 0, &[]).unwrap();
    bench.out(DNLOAD, 0, &[0; 64]).unwrap();
    assert_eq!(bench.status().1, State::DnloadIdle as u8);
}

/// Each request the state machine doesn't allow, in each state it doesn't allow it in.
#[test]
fn requests_out_of_turn_stall_and_are_errors() {
    // dfuIDLE: DNLOAD of nothing, DETACH, CLRSTATUS.
    for (request, data) in [(DNLOAD, &[][..]), (DETACH, &[]), (CLRSTATUS, &[])] {
        let mut bench = Bench::dfu_mode();
        assert_eq!(bench.out(request, 0, data), Err(UsbError::Stall), "{request}");
        assert_eq!(
            bench.status(),
            (Status::StalledPacket as u8, State::Error as u8),
            "{request}"
        );
    }
    // dfuDNLOAD-SYNC: anything but GETSTATUS and GETSTATE, before the block's status is asked for.
    for (request, data) in [(DNLOAD, &[1u8; 4][..]), (ABORT, &[]), (CLRSTATUS, &[])] {
        let mut bench = Bench::dfu_mode();
        bench.out(DNLOAD, 0, &[1; 4]).unwrap();
        assert_eq!(bench.state(), State::DnloadSync as u8);
        assert_eq!(bench.out(request, 1, data), Err(UsbError::Stall), "{request}");
        assert_eq!(bench.status().1, State::Error as u8, "{request}");
    }
    // dfuDNLOAD-IDLE: UPLOAD.
    let mut bench = Bench::dfu_mode();
    bench.out(DNLOAD, 0, &[1; 4]).unwrap();
    bench.status();
    assert_eq!(bench.input(UPLOAD, 0, 4), Err(UsbError::Stall));
    assert_eq!(bench.status().1, State::Error as u8);
    // dfuUPLOAD-IDLE: DNLOAD.
    let mut bench = Bench::dfu_mode();
    bench.download(&[5; 600], 512);
    bench.input(UPLOAD, 0, 512).unwrap();
    assert_eq!(bench.state(), State::UploadIdle as u8);
    assert_eq!(bench.out(DNLOAD, 0, &[1; 4]), Err(UsbError::Stall));
    assert_eq!(bench.status().1, State::Error as u8);
    // A request the wrong way round.
    let mut bench = Bench::dfu_mode();
    assert_eq!(bench.input(DNLOAD, 0, 4), Err(UsbError::Stall));
    assert_eq!(bench.status().1, State::Error as u8);
}

#[test]
fn abort_ends_a_download_or_an_upload() {
    let mut bench = Bench::dfu_mode();
    bench.out(DNLOAD, 0, &[1; 4]).unwrap();
    bench.status();
    bench.out(ABORT, 0, &[]).unwrap();
    assert_eq!(bench.state(), State::DfuIdle as u8);
    assert_eq!(bench.dfu.images().finished, 0);
    // A new download starts at block 0 again.
    bench.out(DNLOAD, 0, &[2; 4]).unwrap();
    assert_eq!(bench.status(), (0, State::DnloadIdle as u8));
    assert_eq!(bench.dfu.images().begun, 2);
}

#[test]
fn a_device_that_is_not_tolerant_waits_for_a_reset_after_manifesting() {
    let mut bench = Bench::new(
        true,
        Config {
            manifestation_tolerant: false,
            ..Config::zephyr()
        },
    );
    assert_eq!(bench.download(&[3; 100], 512), (0, State::ManifestWaitReset as u8));
    assert_eq!(bench.out(DNLOAD, 0, &[1]), Err(UsbError::Stall));
    // The reset starts the image just written: the run-time mode.
    bench.host(|host| {
        host.attach(2).unwrap();
        host.configure(1).unwrap();
    });
    assert!(!bench.dfu.is_dfu_mode());
    assert_eq!(bench.status(), (0, State::AppIdle as u8));
}

#[test]
fn a_reset_in_dfu_idle_stays_in_the_dfu_mode() {
    let mut bench = Bench::new(false, Config::zephyr());
    bench.out(DETACH, 1000, &[]).unwrap();
    for _ in 0..2 {
        bench.host(|host| {
            host.attach(2).unwrap();
            host.configure(1).unwrap();
        });
        assert!(bench.dfu.is_dfu_mode());
        assert_eq!(bench.state(), State::DfuIdle as u8);
    }
}

#[test]
fn detach_lapses_with_no_reset_by_its_timeout() {
    let mut bench = Bench::new(false, Config::zephyr());
    // The host asks for 100 ms, less than wDetachTimeOut's 1000.
    bench.out(DETACH, 100, &[]).unwrap();
    bench.dfu.tick(5000);
    bench.dfu.tick(5099);
    assert_eq!(bench.state(), State::AppDetach as u8);
    bench.dfu.tick(5100);
    assert_eq!(bench.state(), State::AppIdle as u8);
    // A reset now is too late.
    bench.host(|host| {
        host.attach(2).unwrap();
        host.configure(1).unwrap();
    });
    assert!(!bench.dfu.is_dfu_mode());
    // A host asking for more than wDetachTimeOut gets wDetachTimeOut.
    bench.out(DETACH, 60000, &[]).unwrap();
    bench.dfu.tick(0);
    bench.dfu.tick(1000);
    assert_eq!(bench.state(), State::AppIdle as u8);
}

/// No images: one setting all the same, and no DFU mode to detach to.
struct Nothing;

impl Images for Nothing {
    fn count(&self) -> usize {
        0
    }
    fn name(&self, _image: usize) -> &str {
        ""
    }
    fn begin(&mut self, _image: usize) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn write(&mut self, _image: usize, _offset: usize, _data: &[u8]) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn finish(&mut self, _image: usize) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn read(&mut self, _image: usize, _offset: usize, _out: &mut [u8]) -> Result<usize, Status> {
        Err(Status::Target)
    }
}

#[test]
fn with_no_images_there_is_still_an_interface_and_no_detach() {
    for dfu_mode in [false, true] {
        let mut dfu = Dfu::new(Nothing, Config::zephyr(), dfu_mode);
        let mut device = Device::new(Identity::zephyr(4, "DFU"), Speed::High, &mut [&mut dfu]).unwrap();
        let mut classes: [&mut dyn super::Class; 1] = [&mut dfu];
        let mut host = VirtualHost::new(&mut device, &mut classes, (|| {}) as fn(), 3);
        host.attach(2).unwrap();
        host.configure(1).unwrap();
        let mut config = [0u8; 64];
        let length = host
            .control_in(Setup::get_descriptor(CONFIGURATION, 0, 0, 64), &mut config)
            .unwrap();
        assert_eq!((config[4], length), (1, 27));
        assert_eq!(&config[9..11], &[9, 4]);
        if !dfu_mode {
            assert_eq!(
                host.control_out(Setup::new(CLASS | TO_INTERFACE, DETACH, 1000, 0, 0), &[]),
                Err(UsbError::Stall)
            );
        }
    }
}

#[test]
fn a_block_longer_than_the_control_pipe_is_an_error_too() {
    let mut bench = Bench::dfu_mode();
    assert_eq!(bench.out(DNLOAD, 0, &[0; 600]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (Status::StalledPacket as u8, State::Error as u8));
}

#[test]
fn the_run_time_mode_detaches_and_a_reset_starts_the_dfu_mode() {
    let mut bench = Bench::new(false, Config::zephyr());
    assert_eq!(bench.status(), (0, State::AppIdle as u8));
    bench.host(|host| {
        let mut config = [0u8; 64];
        host.control_in(Setup::get_descriptor(CONFIGURATION, 0, 0, 64), &mut config)
            .unwrap();
        assert_eq!(&config[9..18], &[9, 4, 0, 0, 0, 0xfe, 1, PROTOCOL_RUNTIME, 0]);
    });
    // Nothing but DETACH, GETSTATUS and GETSTATE; a refusal isn't an error in the run-time mode.
    assert_eq!(bench.out(DNLOAD, 0, &[1; 4]), Err(UsbError::Stall));
    assert_eq!(bench.status(), (0, State::AppIdle as u8));
    bench.out(DETACH, 1000, &[]).unwrap();
    assert_eq!(bench.state(), State::AppDetach as u8);
    assert!(!bench.dfu.is_dfu_mode());
    bench.host(|host| {
        host.attach(2).unwrap();
        host.configure(1).unwrap();
        let mut config = [0u8; 64];
        host.control_in(Setup::get_descriptor(CONFIGURATION, 0, 0, 64), &mut config)
            .unwrap();
        assert_eq!(config[16], PROTOCOL_DFU);
    });
    assert!(bench.dfu.is_dfu_mode());
    assert_eq!(bench.status(), (0, State::DfuIdle as u8));
    assert_eq!(bench.download(&[9; 40], 512), (0, State::DfuIdle as u8));
}

#[test]
fn a_reset_in_the_middle_of_a_download_gives_it_up() {
    let mut bench = Bench::dfu_mode();
    bench.out(DNLOAD, 0, &[1; 4]).unwrap();
    bench.status();
    bench.host(|host| {
        host.attach(2).unwrap();
        host.configure(1).unwrap();
    });
    assert_eq!(bench.state(), State::DfuIdle as u8);
    assert_eq!(bench.out(DNLOAD, 1, &[1; 4]), Err(UsbError::Stall));
}

#[test]
fn without_upload_upload_is_refused() {
    let mut bench = Bench::new(
        true,
        Config {
            can_upload: false,
            ..Config::zephyr()
        },
    );
    assert_eq!(bench.input(UPLOAD, 0, 64), Err(UsbError::Stall));
    assert_eq!(bench.status().1, State::Error as u8);
}
