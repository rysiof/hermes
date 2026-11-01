//! A display on virtio's GPU, in its 2D commands. Requests go on the control queue, and each comes back
//! with an answer of its own, one at a time. A screen's a resource in the host, with this side's memory as
//! its backing, which is copied by a transfer, then shown by a flush.

use super::queue::{Buffer, SplitQueue, rings_size};
use super::{DEVICE_GPU, SharedMemory, Transport, VirtioError, add_queue, begin, finish, wait_used};
use crate::display::{Capabilities, DisplayError, PixelFormat, Rect, check};

const CONTROL_QUEUE: u16 = 0;
const CURSOR_QUEUE: u16 = 1;
const QUEUE_SIZE: usize = 8;
const REQUEST_AT: usize = rings_size(QUEUE_SIZE) * 2;
const REQUEST_SIZE: usize = 128;
const RESPONSE_AT: usize = REQUEST_AT + REQUEST_SIZE;
const RESPONSE_SIZE: usize = 512;
/// Where the pixels are, as the rest of its memory.
pub const FRAMEBUFFER_AT: usize = (RESPONSE_AT + RESPONSE_SIZE).next_multiple_of(4096);

/// How much shared memory one needs for a screen of this size.
pub const fn memory_for(width: u32, height: u32) -> usize {
    FRAMEBUFFER_AT + (width as usize) * (height as usize) * PIXEL
}

const PIXEL: usize = 4;
const HEADER: usize = 24;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
pub const RESP_OK_NODATA: u32 = 0x1100;
pub const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const FORMAT_B8G8R8X8: u32 = 2;
const RESOURCE: u32 = 1;
const SCANOUT: u32 = 0;
const DISPLAY_INFO_SIZE: usize = HEADER + 16 * 24;

/// A request's words after the header, each little endian. They're all 32-bit but a transfer's offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Request {
    command: u32,
    words: [u32; 10],
    count: usize,
}

impl Request {
    const fn new(command: u32, body: &[u32]) -> Self {
        let mut words = [0; 10];
        let mut index = 0;
        while index < body.len() {
            words[index] = body[index];
            index += 1;
        }
        Self {
            command,
            words,
            count: body.len(),
        }
    }

    fn encode(&self, out: &mut [u8; REQUEST_SIZE]) -> usize {
        out[..4].copy_from_slice(&self.command.to_le_bytes());
        out[4..HEADER].fill(0);
        for (index, word) in self.words[..self.count].iter().enumerate() {
            let at = HEADER + index * 4;
            out[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        HEADER + self.count * 4
    }
}

/// A rectangle, as they all say it.
fn rect_words(rect: &Rect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height]
}

/// What a response to GET_DISPLAY_INFO says of scanout 0: width and height if enabled.
pub fn parse_first_scanout(response: &[u8; DISPLAY_INFO_SIZE]) -> Option<(u32, u32)> {
    let word = |at: usize| u32::from_le_bytes([response[at], response[at + 1], response[at + 2], response[at + 3]]);
    let first = HEADER;
    let enabled = word(first + 16);
    (enabled != 0).then(|| (word(first + 8), word(first + 12)))
}

pub struct VirtioGpu<T, M> {
    transport: T,
    memory: M,
    control: SplitQueue<QUEUE_SIZE>,
    _cursor: SplitQueue<QUEUE_SIZE>,
    width: u32,
    height: u32,
    scanout: Option<(u32, u32)>,
}

impl<T: Transport, M: SharedMemory> VirtioGpu<T, M> {
    /// Takes a device from reset to showing a blank screen of this size, in the top left of its first
    /// scanout, whose actual size is what it says.
    pub fn new(mut transport: T, mut memory: M, width: u32, height: u32) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_GPU {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < memory_for(width, height) {
            return Err(VirtioError::BadBuffer);
        }
        begin(&mut transport, 0)?;
        let control = add_queue(&mut transport, &mut memory, CONTROL_QUEUE, 0)?;
        let cursor = add_queue(&mut transport, &mut memory, CURSOR_QUEUE, rings_size(QUEUE_SIZE))?;
        finish(&mut transport);
        let mut this = Self {
            transport,
            memory,
            control,
            _cursor: cursor,
            width,
            height,
            scanout: None,
        };
        this.scanout = this.display_info()?;
        // Black, as a static is all zeros, and so it starts.
        let pixels = (width as usize * height as usize * PIXEL) as u32;
        let backing = this.memory.base() + FRAMEBUFFER_AT as u64;
        this.command(Request::new(
            CMD_RESOURCE_CREATE_2D,
            &[RESOURCE, FORMAT_B8G8R8X8, width, height],
        ))?;
        this.command(Request::new(
            CMD_RESOURCE_ATTACH_BACKING,
            &[RESOURCE, 1, backing as u32, (backing >> 32) as u32, pixels, 0],
        ))?;
        this.set_scanout(RESOURCE)?;
        Ok(this)
    }

    pub const fn capabilities(&self) -> Capabilities {
        Capabilities {
            width: self.width,
            height: self.height,
            format: PixelFormat::Xrgb8888,
        }
    }

    pub const fn scanout(&self) -> Option<(u32, u32)> {
        self.scanout
    }

    fn whole(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }

    fn exchange(&mut self, request: Request, answer: usize) -> Result<u32, VirtioError> {
        let mut bytes = [0; REQUEST_SIZE];
        let length = request.encode(&mut bytes);
        self.memory.write(REQUEST_AT, &bytes[..length]);
        self.memory.write(RESPONSE_AT, &[0; RESPONSE_SIZE]);
        let out = Buffer {
            offset: REQUEST_AT,
            len: length as u32,
            device_writes: false,
        };
        let back = Buffer {
            offset: RESPONSE_AT,
            len: answer as u32,
            device_writes: true,
        };
        self.control.add(&mut self.memory, &[out, back])?;
        if self.control.should_notify(&self.memory) {
            self.transport.notify(CONTROL_QUEUE);
        }
        let used = wait_used::<T, M, QUEUE_SIZE>(&mut self.control, &self.memory)?;
        if (used.len as usize) < HEADER {
            return Err(VirtioError::Corrupt);
        }
        let mut header = [0; 4];
        self.memory.read(RESPONSE_AT, &mut header);
        Ok(u32::from_le_bytes(header))
    }

    /// A command with nothing to say but whether it worked. The device's error codes are all the same here.
    fn command(&mut self, request: Request) -> Result<(), VirtioError> {
        if self.exchange(request, HEADER)? == RESP_OK_NODATA {
            Ok(())
        } else {
            Err(VirtioError::Device)
        }
    }

    fn display_info(&mut self) -> Result<Option<(u32, u32)>, VirtioError> {
        if self.exchange(Request::new(CMD_GET_DISPLAY_INFO, &[]), DISPLAY_INFO_SIZE)? != RESP_OK_DISPLAY_INFO {
            return Err(VirtioError::Device);
        }
        let mut response = [0; DISPLAY_INFO_SIZE];
        self.memory.read(RESPONSE_AT, &mut response);
        Ok(parse_first_scanout(&response))
    }

    fn set_scanout(&mut self, resource: u32) -> Result<(), VirtioError> {
        let [x, y, width, height] = rect_words(&self.whole());
        self.command(Request::new(CMD_SET_SCANOUT, &[x, y, width, height, SCANOUT, resource]))
    }

    /// A rectangle into its memory, across, and on the screen.
    pub fn write(&mut self, rect: Rect, pitch: u32, pixels: &[u8]) -> Result<(), DisplayError> {
        check(&self.capabilities(), &rect, pitch, pixels.len())?;
        let row_bytes = rect.width as usize * PIXEL;
        for row in 0..rect.height as usize {
            let from = row * pitch as usize * PIXEL;
            let to = (rect.y as usize + row) * self.width as usize * PIXEL + rect.x as usize * PIXEL;
            self.memory.write(FRAMEBUFFER_AT + to, &pixels[from..from + row_bytes]);
        }
        let device = |_| DisplayError::Device;
        let [x, y, width, height] = rect_words(&rect);
        let offset = (u64::from(rect.y) * u64::from(self.width) + u64::from(rect.x)) * PIXEL as u64;
        self.command(Request::new(
            CMD_TRANSFER_TO_HOST_2D,
            &[x, y, width, height, offset as u32, (offset >> 32) as u32, RESOURCE, 0],
        ))
        .map_err(device)?;
        self.command(Request::new(CMD_RESOURCE_FLUSH, &[x, y, width, height, RESOURCE, 0]))
            .map_err(device)
    }

    pub fn set_blanking(&mut self, blank: bool) -> Result<(), DisplayError> {
        self.set_scanout(if blank { 0 } else { RESOURCE })
            .map_err(|_| DisplayError::Device)?;
        if !blank {
            // A scanout coming back shows what's there only once it's told to.
            let [x, y, width, height] = rect_words(&self.whole());
            self.command(Request::new(CMD_RESOURCE_FLUSH, &[x, y, width, height, RESOURCE, 0]))
                .map_err(|_| DisplayError::Device)?;
        }
        Ok(())
    }

    /// Gives back what it had, as it'd be for a real one that needs its memory back.
    pub fn unref(&mut self) -> Result<(), VirtioError> {
        self.command(Request::new(CMD_RESOURCE_UNREF, &[RESOURCE, 0]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_laid_out_as_the_specification_has_it() {
        let mut bytes = [0xff; REQUEST_SIZE];
        let length = Request::new(CMD_RESOURCE_CREATE_2D, &[1, 2, 640, 480]).encode(&mut bytes);
        assert_eq!(length, 24 + 16);
        assert_eq!(&bytes[..4], &0x101u32.to_le_bytes());
        // The rest of the header's zero: no fence, and no context.
        assert_eq!(&bytes[4..24], &[0; 20]);
        assert_eq!(&bytes[32..40], &[0x80, 2, 0, 0, 0xe0, 1, 0, 0]);
    }

    #[test]
    fn a_disabled_scanout_says_nothing() {
        let mut response = [0; DISPLAY_INFO_SIZE];
        assert_eq!(parse_first_scanout(&response), None);
        response[HEADER + 8..HEADER + 12].copy_from_slice(&1280u32.to_le_bytes());
        response[HEADER + 12..HEADER + 16].copy_from_slice(&800u32.to_le_bytes());
        response[HEADER + 16] = 1;
        assert_eq!(parse_first_scanout(&response), Some((1280, 800)));
    }

    #[test]
    fn memory_is_enough_for_the_pixels() {
        assert_eq!(memory_for(2, 2), FRAMEBUFFER_AT + 16);
        assert_eq!(FRAMEBUFFER_AT % 4096, 0);
    }
}
