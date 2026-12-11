//! USB's Device Firmware Upgrade class, 1.1, as Zephyr's `usbd_dfu`: an interface with no endpoints, whose
//! class requests on the control pipe move an image down to the device in blocks, and back up.
//!
//! **Two modes.** In the run-time mode the device does what it's for, and its DFU interface (protocol 1) only
//! answers DFU_DETACH, after which a bus reset within its wValue, no longer than wDetachTimeOut, puts it in the
//! DFU mode, as DFU 1.1's 5.1 has it with bitWillDetach clear: the host resets the device itself. With no reset
//! by then ([`Dfu::tick`]) it's back in appIDLE; with no image, DFU_DETACH is refused. In the DFU mode the
//! interface (protocol 2) has a setting for each image, named by its string, and SET_INTERFACE chooses which a
//! download or upload is of. A reset in dfuMANIFEST-WAIT-RESET starts the run-time mode again; any other reset in
//! the DFU mode stays in it, as `reset` below says why. Blocks are written before DFU_GETSTATUS is answered, so
//! dfuDNBUSY is never said, as Zephyr's is.
//!
//! **The state machine** is DFU 1.1's appendix A, and every request it doesn't allow in a state is refused
//! with a STALL and, in the DFU mode, puts the device in dfuERROR with errSTALLEDPKT, which only
//! DFU_CLRSTATUS leaves. A download is DFU_DNLOAD's blocks numbered from 0 in order, each answered by
//! DFU_GETSTATUS, at which the block's written; a block out of order is errADDRESS. A DFU_DNLOAD with no data
//! ends it: the next DFU_GETSTATUS has the image finished (manifested) and says dfuIDLE, the device being
//! manifestation tolerant, or dfuMANIFEST-WAIT-RESET if it isn't. An upload is DFU_UPLOAD's blocks, the
//! first of which starts at the image's beginning, until one shorter than asked for. Neither may be longer
//! than wTransferSize.
//!
//! What an image is, and where its blocks go, is the [`Images`] the class is given: in the kernel, the
//! secondary slot by `flash_img`.

use super::{Class, EndpointSpec, Setup, Stall, Writer};
use crate::usb::request_type::{CLASS, INTERFACE};

pub const CLASS_APPLICATION: u8 = 0xfe;
pub const SUBCLASS_DFU: u8 = 0x01;
pub const PROTOCOL_RUNTIME: u8 = 0x01;
pub const PROTOCOL_DFU: u8 = 0x02;
pub const FUNCTIONAL: u8 = 0x21;
pub const VERSION: u16 = 0x0110;

pub const DETACH: u8 = 0;
pub const DNLOAD: u8 = 1;
pub const UPLOAD: u8 = 2;
pub const GETSTATUS: u8 = 3;
pub const CLRSTATUS: u8 = 4;
pub const GETSTATE: u8 = 5;
pub const ABORT: u8 = 6;

pub const CAN_DNLOAD: u8 = 1 << 0;
pub const CAN_UPLOAD: u8 = 1 << 1;
pub const MANIFESTATION_TOLERANT: u8 = 1 << 2;
pub const WILL_DETACH: u8 = 1 << 3;

/// The most images, and so settings, in the DFU mode.
pub const MAX_IMAGES: usize = 4;

/// bState.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    AppIdle = 0,
    AppDetach = 1,
    DfuIdle = 2,
    DnloadSync = 3,
    DnBusy = 4,
    DnloadIdle = 5,
    ManifestSync = 6,
    Manifest = 7,
    ManifestWaitReset = 8,
    UploadIdle = 9,
    Error = 10,
}

/// bStatus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Status {
    Ok = 0x00,
    Target = 0x01,
    File = 0x02,
    Write = 0x03,
    Erase = 0x04,
    CheckErased = 0x05,
    Prog = 0x06,
    Verify = 0x07,
    Address = 0x08,
    NotDone = 0x09,
    Firmware = 0x0a,
    Vendor = 0x0b,
    UsbReset = 0x0c,
    PowerOnReset = 0x0d,
    Unknown = 0x0e,
    StalledPacket = 0x0f,
}

/// Where a device's images are, and how they're written and read.
pub trait Images {
    /// How many there are, each a setting of the interface in the DFU mode, at most [`MAX_IMAGES`].
    fn count(&self) -> usize;
    /// An image's name, as its setting's string says.
    fn name(&self, image: usize) -> &str;
    /// The download of an image starts.
    fn begin(&mut self, image: usize) -> Result<(), Status>;
    /// More of it, at `offset`.
    fn write(&mut self, image: usize, offset: usize, data: &[u8]) -> Result<(), Status>;
    /// It's all come: whatever finishes an image, such as checking it.
    fn finish(&mut self, image: usize) -> Result<(), Status>;
    /// What's at `offset` of an image, into `out`, saying how much there was; less than asked for is its end.
    fn read(&mut self, image: usize, offset: usize, out: &mut [u8]) -> Result<usize, Status>;
}

/// What the class was set up with: Kconfig's in the kernel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// wTransferSize: the most a block may be, at most the control pipe's 512.
    pub transfer_size: u16,
    pub can_upload: bool,
    pub manifestation_tolerant: bool,
    /// bwPollTimeout, in milliseconds.
    pub poll_timeout_ms: u32,
    /// wDetachTimeOut, in milliseconds.
    pub detach_timeout_ms: u16,
}

impl Config {
    pub const fn zephyr() -> Self {
        Self {
            transfer_size: 512,
            can_upload: true,
            manifestation_tolerant: true,
            poll_timeout_ms: 10,
            detach_timeout_ms: 1000,
        }
    }
}

/// What's been done, for a test or a user to look at.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    pub blocks_written: u32,
    pub bytes_written: u32,
    pub blocks_read: u32,
    /// Downloads finished, their images' `finish` having said yes.
    pub downloads: u32,
    pub errors: u32,
}

/// The DFU class over `I`, in the run-time mode or the DFU mode.
pub struct Dfu<I: Images> {
    images: I,
    config: Config,
    dfu_mode: bool,
    state: State,
    status: Status,
    image: usize,
    /// The block a download expects next, and how far into the image it's come.
    next_block: u16,
    offset: usize,
    /// The block DFU_DNLOAD brought, written at the DFU_GETSTATUS after it.
    block: [u8; 512],
    block_length: usize,
    /// How long appDETACH waits for a reset, and when it started, as the first tick after DFU_DETACH saw it.
    detach_wait_ms: u16,
    detached_at: Option<u64>,
    counts: Counts,
}

impl<I: Images> Dfu<I> {
    /// A device that starts in the DFU mode with `dfu_mode`, as a bootloader's does, or in the run-time mode.
    pub const fn new(images: I, config: Config, dfu_mode: bool) -> Self {
        Self {
            images,
            config,
            dfu_mode,
            state: if dfu_mode { State::DfuIdle } else { State::AppIdle },
            status: Status::Ok,
            image: 0,
            next_block: 0,
            offset: 0,
            block: [0; 512],
            block_length: 0,
            detach_wait_ms: 0,
            detached_at: None,
            counts: Counts {
                blocks_written: 0,
                bytes_written: 0,
                blocks_read: 0,
                downloads: 0,
                errors: 0,
            },
        }
    }

    /// Starts in the DFU mode, or the run-time mode, afresh: before the device is enabled.
    pub fn set_dfu_mode(&mut self) {
        self.dfu_mode = true;
        self.state = State::DfuIdle;
        self.status = Status::Ok;
        self.image = 0;
    }

    /// The time, for wDetachTimeOut: in appDETACH, once the host's time is up with no reset, back to appIDLE.
    pub fn tick(&mut self, now_ms: u64) {
        if self.state != State::AppDetach {
            return;
        }
        let detached_at = *self.detached_at.get_or_insert(now_ms);
        if now_ms.saturating_sub(detached_at) >= u64::from(self.detach_wait_ms) {
            self.state = State::AppIdle;
            self.detached_at = None;
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn is_dfu_mode(&self) -> bool {
        self.dfu_mode
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    pub fn images(&mut self) -> &mut I {
        &mut self.images
    }

    fn attributes(&self) -> u8 {
        CAN_DNLOAD
            | if self.config.can_upload { CAN_UPLOAD } else { 0 }
            | if self.config.manifestation_tolerant {
                MANIFESTATION_TOLERANT
            } else {
                0
            }
    }

    fn transfer_size(&self) -> usize {
        usize::from(self.config.transfer_size).min(self.block.len())
    }

    /// A request the state doesn't allow: a STALL, and in the DFU mode dfuERROR.
    fn refuse(&mut self, status: Status) -> Result<usize, Stall> {
        if self.dfu_mode {
            self.fail(status);
        }
        Err(Stall)
    }

    fn fail(&mut self, status: Status) {
        self.state = State::Error;
        self.status = status;
        self.counts.errors += 1;
    }

    /// DFU_GETSTATUS's six bytes, once the state's moved on as asking for them moves it.
    fn get_status(&mut self, reply: &mut [u8]) -> Result<usize, Stall> {
        match self.state {
            State::DnloadSync | State::DnBusy => {
                let result = self
                    .images
                    .write(self.image, self.offset, &self.block[..self.block_length]);
                match result {
                    Ok(()) => {
                        self.offset += self.block_length;
                        self.next_block = self.next_block.wrapping_add(1);
                        self.counts.blocks_written += 1;
                        self.counts.bytes_written += self.block_length as u32;
                        self.state = State::DnloadIdle;
                    }
                    Err(status) => self.fail(status),
                }
            }
            State::ManifestSync => match self.images.finish(self.image) {
                Ok(()) => {
                    self.counts.downloads += 1;
                    self.state = if self.config.manifestation_tolerant {
                        State::DfuIdle
                    } else {
                        State::ManifestWaitReset
                    };
                }
                Err(status) => self.fail(status),
            },
            _ => {}
        }
        let timeout = self.config.poll_timeout_ms.to_le_bytes();
        let status = [
            self.status as u8,
            timeout[0],
            timeout[1],
            timeout[2],
            self.state as u8,
            0,
        ];
        let length = status.len().min(reply.len());
        reply[..length].copy_from_slice(&status[..length]);
        Ok(length)
    }

    fn get_state(&self, reply: &mut [u8]) -> Result<usize, Stall> {
        let Some(first) = reply.first_mut() else {
            return Err(Stall);
        };
        *first = self.state as u8;
        Ok(1)
    }

    fn dnload(&mut self, setup: &Setup, data: &[u8]) -> Result<usize, Stall> {
        let length = usize::from(setup.length);
        if length > self.transfer_size() || data.len() != length {
            return self.refuse(Status::StalledPacket);
        }
        match self.state {
            State::DfuIdle if length > 0 => {
                if setup.value != 0 {
                    // A download starts at block 0.
                    self.fail(Status::Address);
                    return Err(Stall);
                }
                if let Err(status) = self.images.begin(self.image) {
                    self.fail(status);
                    return Err(Stall);
                }
                self.offset = 0;
                self.next_block = 0;
            }
            State::DnloadIdle if length > 0 => {
                if setup.value != self.next_block {
                    self.fail(Status::Address);
                    return Err(Stall);
                }
            }
            State::DnloadIdle => {
                self.state = State::ManifestSync;
                return Ok(0);
            }
            _ => return self.refuse(Status::StalledPacket),
        }
        self.block[..length].copy_from_slice(data);
        self.block_length = length;
        self.state = State::DnloadSync;
        Ok(0)
    }

    fn upload(&mut self, setup: &Setup, reply: &mut [u8]) -> Result<usize, Stall> {
        let length = usize::from(setup.length);
        if !self.config.can_upload || length > self.transfer_size() || length > reply.len() {
            return self.refuse(Status::StalledPacket);
        }
        match self.state {
            State::DfuIdle => {
                self.offset = 0;
                self.next_block = 0;
            }
            State::UploadIdle => {}
            _ => return self.refuse(Status::StalledPacket),
        }
        if setup.value != self.next_block {
            self.fail(Status::Address);
            return Err(Stall);
        }
        match self.images.read(self.image, self.offset, &mut reply[..length]) {
            Ok(got) => {
                let got = got.min(length);
                self.offset += got;
                self.next_block = self.next_block.wrapping_add(1);
                self.counts.blocks_read += 1;
                // A short block is the last.
                self.state = if got < length {
                    State::DfuIdle
                } else {
                    State::UploadIdle
                };
                Ok(got)
            }
            Err(status) => {
                self.fail(status);
                Err(Stall)
            }
        }
    }

    fn dfu_mode_request(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        // DFU 1.1's A.2.8: in dfuMANIFEST-WAIT-RESET only a reset is heard.
        if self.state == State::ManifestWaitReset {
            return Err(Stall);
        }
        match (setup.request, self.state) {
            (GETSTATUS, _) => self.get_status(reply),
            (GETSTATE, _) => self.get_state(reply),
            (CLRSTATUS, State::Error) => {
                self.state = State::DfuIdle;
                self.status = Status::Ok;
                Ok(0)
            }
            (ABORT, State::DfuIdle | State::DnloadIdle | State::UploadIdle) => {
                self.state = State::DfuIdle;
                Ok(0)
            }
            (DNLOAD, _) => self.dnload(setup, data),
            (UPLOAD, _) => self.upload(setup, reply),
            _ => self.refuse(Status::StalledPacket),
        }
    }

    fn runtime_request(&mut self, setup: &Setup, reply: &mut [u8]) -> Result<usize, Stall> {
        match (setup.request, self.state) {
            // With no image to take, there's no DFU mode to go to.
            (DETACH, State::AppIdle) if self.images.count() > 0 => {
                self.state = State::AppDetach;
                // DFU 1.1's 6.1.1: wValue is how long the host gives itself to reset the device, no longer
                // than wDetachTimeOut.
                self.detach_wait_ms = setup.value.min(self.config.detach_timeout_ms);
                self.detached_at = None;
                Ok(0)
            }
            (GETSTATUS, _) => self.get_status(reply),
            (GETSTATE, _) => self.get_state(reply),
            _ => Err(Stall),
        }
    }
}

const NO_ENDPOINTS: [EndpointSpec; 0] = [];

impl<I: Images> Class for Dfu<I> {
    fn interfaces(&self) -> u8 {
        1
    }

    fn endpoints(&self) -> &[EndpointSpec] {
        &NO_ENDPOINTS
    }

    fn descriptors(&self, out: &mut Writer<'_>) {
        if self.dfu_mode {
            // Setting 0 is always there, an image's or not, as the interface is counted either way.
            for image in 0..self.images.count().clamp(1, MAX_IMAGES) {
                out.interface(
                    0,
                    image as u8,
                    0,
                    (CLASS_APPLICATION, SUBCLASS_DFU, PROTOCOL_DFU),
                    out.string(image as u8),
                );
            }
        } else {
            out.interface(0, 0, 0, (CLASS_APPLICATION, SUBCLASS_DFU, PROTOCOL_RUNTIME), 0);
        }
        let [detach_low, detach_high] = self.config.detach_timeout_ms.to_le_bytes();
        let [size_low, size_high] = (self.transfer_size() as u16).to_le_bytes();
        let [version_low, version_high] = VERSION.to_le_bytes();
        out.raw(&[
            9,
            FUNCTIONAL,
            self.attributes(),
            detach_low,
            detach_high,
            size_low,
            size_high,
            version_low,
            version_high,
        ]);
    }

    fn alternates(&self, _interface: u8) -> u8 {
        if self.dfu_mode {
            self.images.count().clamp(1, MAX_IMAGES) as u8
        } else {
            1
        }
    }

    fn set_alternate(&mut self, _interface: u8, alternate: u8) {
        self.image = usize::from(alternate);
    }

    fn reset(&mut self) {
        // DFU 1.1's appendix A: a reset in appDETACH, before wDetachTimeOut's up, starts the DFU mode; one in
        // dfuMANIFEST-WAIT-RESET starts the image just written, the run-time mode. Every other reset in the DFU
        // mode stays in it, in dfuIDLE, a transfer given up: DFU 1.1 has a device whose firmware is valid go
        // back to the run-time mode, but Linux resets a device again as it enumerates it afresh after the
        // detach, which would undo it.
        match self.state {
            State::AppDetach => {
                self.dfu_mode = true;
                self.state = State::DfuIdle;
                self.status = Status::Ok;
                self.image = 0;
            }
            State::AppIdle => {}
            State::ManifestWaitReset => {
                self.dfu_mode = false;
                self.state = State::AppIdle;
                self.status = Status::Ok;
                self.image = 0;
            }
            _ => {
                self.state = State::DfuIdle;
                self.status = Status::Ok;
            }
        }
    }

    fn control_refused(&mut self, setup: &Setup) {
        // A block longer than the control pipe takes, which the device refused before it got here.
        if setup.request_type & 0x60 == CLASS && setup.request == DNLOAD {
            let _ = self.refuse(Status::StalledPacket);
        }
    }

    fn control(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        if setup.request_type & 0x60 != CLASS || setup.request_type & 0x1f != INTERFACE || setup.index & 0xff != 0 {
            return Err(Stall);
        }
        // Each request's direction is its own; one the other way is no request of DFU's.
        let is_in = matches!(setup.request, UPLOAD | GETSTATUS | GETSTATE);
        if setup.is_in() != is_in {
            return self.refuse(Status::StalledPacket);
        }
        if self.dfu_mode {
            self.dfu_mode_request(setup, data, reply)
        } else {
            self.runtime_request(setup, reply)
        }
    }

    fn string(&self, index: u8) -> Option<&str> {
        let index = usize::from(index);
        // There whichever the mode, so that the device numbers them as it binds the class.
        (index < self.images.count().min(MAX_IMAGES)).then(|| self.images.name(index))
    }
}

#[cfg(test)]
mod tests;
