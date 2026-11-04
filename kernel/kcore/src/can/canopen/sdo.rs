//! Service data objects, CiA 301 §7.2.4: a client reading and writing a server's dictionary, by
//! expedited transfers of up to 4 bytes, segments of 7 answered one by one, or blocks of up to 127
//! segments answered once, with a CRC. The server's here, and a client for expedited and segmented
//! transfers, which is what a node needs of one.

use super::od::Abort;

/// How long a transfer under way waits for the other end before giving up on it.
pub const SDO_TIMEOUT_MS: u64 = 1000;
/// The most segments a block has, as the protocol's sequence numbers go.
pub const MAX_BLOCK: u8 = 127;

/// CRC-16-CCITT, as SDO block transfers have it: x^16 + x^12 + x^5 + 1, from 0.
pub fn crc16(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, byte| {
        let mut crc = crc ^ u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 };
        }
        crc
    })
}

/// What a server's node does with what's read and written, so that it can keep its own rules.
pub trait Objects {
    /// Copies a value out for a client, or says why not.
    fn read(&mut self, index: u16, sub: u8, out: &mut [u8]) -> Result<usize, Abort>;
    /// Whether a client may write to this at all, before any of the value has come.
    fn may_write(&mut self, index: u16, sub: u8) -> Result<(), Abort>;
    /// Writes a value from a client, or says why not. `Later` says the node will answer when it's done.
    fn write(&mut self, index: u16, sub: u8, data: &[u8]) -> Result<Written, Abort>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Written {
    Done,
    /// It takes longer than a frame does, such as storing the dictionary: `SdoServer::finish` answers.
    Later,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    Downloading {
        toggle: bool,
        expected: Option<usize>,
    },
    Uploading {
        toggle: bool,
        sent: usize,
    },
    BlockDownloading {
        sequence: u8,
        crc: bool,
        expected: Option<usize>,
        last: bool,
    },
    BlockDownloadEnd {
        crc: bool,
        expected: Option<usize>,
    },
    BlockUploadStarting {
        block: u8,
        crc: bool,
    },
    /// Segments of a block going out from `start`, `sent` of them so far.
    BlockUploading {
        block: u8,
        crc: bool,
        start: usize,
        sent: u8,
    },
    BlockUploadWaiting {
        block: u8,
        crc: bool,
        start: usize,
        sent: u8,
    },
    BlockUploadEnd,
    /// A write the node finishes in its own time.
    Writing {
        response: [u8; 8],
    },
}

/// The server: one transfer at a time, with a buffer of `N` bytes for a whole value.
pub struct SdoServer<const N: usize = 1024> {
    state: State,
    index: u16,
    sub: u8,
    buffer: [u8; N],
    length: usize,
    deadline: u64,
    /// The block size this server asks for, which a controller with a small FIFO wants small.
    block_size: u8,
    out: Option<[u8; 8]>,
}

fn header(command: u8, index: u16, sub: u8) -> [u8; 8] {
    let index = index.to_le_bytes();
    [command, index[0], index[1], sub, 0, 0, 0, 0]
}

/// An abort transfer request, from either end.
pub fn abort_frame(index: u16, sub: u8, abort: u32) -> [u8; 8] {
    let mut frame = header(0x80, index, sub);
    frame[4..].copy_from_slice(&abort.to_le_bytes());
    frame
}

fn multiplexer(request: &[u8; 8]) -> (u16, u8) {
    (u16::from_le_bytes([request[1], request[2]]), request[3])
}

impl<const N: usize> Default for SdoServer<N> {
    fn default() -> Self {
        Self::new(MAX_BLOCK)
    }
}

impl<const N: usize> SdoServer<N> {
    pub const fn new(block_size: u8) -> Self {
        Self {
            state: State::Idle,
            index: 0,
            sub: 0,
            buffer: [0; N],
            length: 0,
            deadline: 0,
            block_size,
            out: None,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    pub fn set_block_size(&mut self, block_size: u8) {
        self.block_size = block_size.clamp(1, MAX_BLOCK);
    }

    /// When it next has something to do by itself, if it's waiting on the client.
    pub fn deadline(&self) -> Option<u64> {
        match self.state {
            State::Idle | State::Writing { .. } => None,
            _ => Some(self.deadline),
        }
    }

    fn abort(&mut self, abort: Abort) {
        self.out = Some(abort_frame(self.index, self.sub, abort.code()));
        self.state = State::Idle;
    }

    /// The next frame to send, if any: an answer, or a block's next segment.
    pub fn take(&mut self) -> Option<[u8; 8]> {
        if let Some(frame) = self.out.take() {
            return Some(frame);
        }
        let State::BlockUploading {
            block,
            crc,
            start,
            sent,
        } = self.state
        else {
            return None;
        };
        let at = start + usize::from(sent) * 7;
        let chunk = &self.buffer[at..self.length.max(at)][..(self.length - at).min(7)];
        let sequence = sent + 1;
        let last = at + chunk.len() >= self.length;
        let mut frame = [0; 8];
        frame[0] = sequence | if last { 0x80 } else { 0 };
        frame[1..=chunk.len()].copy_from_slice(chunk);
        self.state = if last || sequence == block {
            State::BlockUploadWaiting {
                block,
                crc,
                start,
                sent: sequence,
            }
        } else {
            State::BlockUploading {
                block,
                crc,
                start,
                sent: sequence,
            }
        };
        Some(frame)
    }

    /// Gives up on a transfer the client has left too long.
    pub fn poll(&mut self, now: u64) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.abort(Abort::Timeout);
        }
    }

    /// Ends a write the node said it would finish later, with an answer or an abort.
    pub fn finish(&mut self, result: Result<(), Abort>) {
        if let State::Writing { response } = self.state {
            self.state = State::Idle;
            match result {
                Ok(()) => self.out = Some(response),
                Err(abort) => self.abort(abort),
            }
        }
    }

    fn write(&mut self, objects: &mut dyn Objects, response: [u8; 8]) {
        let (index, sub, length) = (self.index, self.sub, self.length);
        match objects.write(index, sub, &self.buffer[..length]) {
            Ok(Written::Done) => {
                self.state = State::Idle;
                self.out = Some(response);
            }
            Ok(Written::Later) => self.state = State::Writing { response },
            Err(abort) => self.abort(abort),
        }
    }

    /// A request from the client.
    pub fn on_request(&mut self, request: &[u8], now: u64, objects: &mut dyn Objects) {
        let Ok(request) = <&[u8; 8]>::try_from(request) else {
            // CiA 301 has every SDO frame 8 bytes long.
            return;
        };
        self.deadline = now + SDO_TIMEOUT_MS;
        let command = request[0];
        // In a block download, every frame but an abort is a segment, whatever its first byte.
        if let State::BlockDownloading { .. } = self.state {
            if command == 0x80 && multiplexer(request) == (self.index, self.sub) {
                self.state = State::Idle;
                return;
            }
            return self.block_segment(request);
        }
        match command >> 5 {
            1 => self.initiate_download(request, objects),
            0 => self.download_segment(request, objects),
            2 => self.initiate_upload(request, objects),
            3 => self.upload_segment(request),
            4 => self.state = State::Idle,
            6 if command & 1 == 0 => self.initiate_block_download(request, objects),
            6 => self.end_block_download(request, objects),
            5 => self.block_upload(request, objects),
            _ => self.abort(Abort::Command),
        }
    }

    fn initiate_download(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        (self.index, self.sub) = multiplexer(request);
        self.state = State::Idle;
        if let Err(abort) = objects.may_write(self.index, self.sub) {
            return self.abort(abort);
        }
        let expedited = request[0] & 0x02 != 0;
        let sized = request[0] & 0x01 != 0;
        let response = header(0x60, self.index, self.sub);
        if expedited {
            let length = if sized { 4 - usize::from(request[0] >> 2 & 3) } else { 4 };
            self.buffer[..length].copy_from_slice(&request[4..4 + length]);
            self.length = length;
            return self.write(objects, response);
        }
        let expected = sized.then(|| u32::from_le_bytes([request[4], request[5], request[6], request[7]]) as usize);
        if expected.is_some_and(|size| size > N) {
            return self.abort(Abort::TooLong);
        }
        self.length = 0;
        self.state = State::Downloading {
            toggle: false,
            expected,
        };
        self.out = Some(response);
    }

    fn download_segment(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        let State::Downloading { toggle, expected } = self.state else {
            return self.abort(Abort::Command);
        };
        if (request[0] & 0x10 != 0) != toggle {
            return self.abort(Abort::Toggle);
        }
        let count = 7 - usize::from(request[0] >> 1 & 7);
        if self.length + count > N {
            return self.abort(Abort::TooLong);
        }
        self.buffer[self.length..self.length + count].copy_from_slice(&request[1..1 + count]);
        self.length += count;
        let response = [0x20 | request[0] & 0x10, 0, 0, 0, 0, 0, 0, 0];
        if request[0] & 0x01 == 0 {
            self.state = State::Downloading {
                toggle: !toggle,
                expected,
            };
            self.out = Some(response);
            return;
        }
        if expected.is_some_and(|size| size != self.length) {
            return self.abort(Abort::Length);
        }
        self.write(objects, response);
    }

    fn initiate_upload(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        (self.index, self.sub) = multiplexer(request);
        self.state = State::Idle;
        let (index, sub) = (self.index, self.sub);
        let length = match objects.read(index, sub, &mut self.buffer) {
            Ok(length) => length,
            Err(abort) => return self.abort(abort),
        };
        self.length = length;
        if (1..=4).contains(&length) {
            let mut response = header(0x43 | ((4 - length) as u8) << 2, index, sub);
            response[4..4 + length].copy_from_slice(&self.buffer[..length]);
            self.out = Some(response);
            return;
        }
        let mut response = header(0x41, index, sub);
        response[4..].copy_from_slice(&(length as u32).to_le_bytes());
        self.out = Some(response);
        self.state = State::Uploading { toggle: false, sent: 0 };
    }

    fn upload_segment(&mut self, request: &[u8; 8]) {
        let State::Uploading { toggle, sent } = self.state else {
            return self.abort(Abort::Command);
        };
        if (request[0] & 0x10 != 0) != toggle {
            return self.abort(Abort::Toggle);
        }
        let count = (self.length - sent).min(7);
        let last = sent + count == self.length;
        let mut response = [0; 8];
        response[0] = request[0] & 0x10 | ((7 - count) as u8) << 1 | u8::from(last);
        response[1..1 + count].copy_from_slice(&self.buffer[sent..sent + count]);
        self.out = Some(response);
        self.state = if last {
            State::Idle
        } else {
            State::Uploading {
                toggle: !toggle,
                sent: sent + count,
            }
        };
    }

    fn initiate_block_download(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        (self.index, self.sub) = multiplexer(request);
        self.state = State::Idle;
        if let Err(abort) = objects.may_write(self.index, self.sub) {
            return self.abort(abort);
        }
        let crc = request[0] & 0x04 != 0;
        let expected = (request[0] & 0x02 != 0)
            .then(|| u32::from_le_bytes([request[4], request[5], request[6], request[7]]) as usize);
        if expected.is_some_and(|size| size > N) {
            return self.abort(Abort::TooLong);
        }
        self.length = 0;
        let mut response = header(0xa4, self.index, self.sub);
        response[4] = self.block_size;
        self.out = Some(response);
        self.state = State::BlockDownloading {
            sequence: 0,
            crc,
            expected,
            last: false,
        };
    }

    fn block_segment(&mut self, request: &[u8; 8]) {
        let State::BlockDownloading {
            mut sequence,
            crc,
            expected,
            mut last,
        } = self.state
        else {
            return;
        };
        let number = request[0] & 0x7f;
        let ends = request[0] & 0x80 != 0;
        // A segment out of order is dropped, and so is every one after it, until the block's last
        // says to acknowledge what came in order so that the client sends the rest again.
        if number == sequence + 1 && !last {
            // A full buffer takes no more: even a last segment has a byte in it.
            if self.length >= N {
                return self.abort(Abort::TooLong);
            }
            let room = (N - self.length).min(7);
            self.buffer[self.length..self.length + room].copy_from_slice(&request[1..1 + room]);
            // What's past the buffer can only be padding, which the end says, or too much, which it finds.
            self.length += 7;
            sequence = number;
            last = ends;
        } else if number == 0 || number > self.block_size {
            return self.abort(Abort::Sequence);
        }
        if number == self.block_size || ends {
            let ack = [0xa2, sequence, self.block_size, 0, 0, 0, 0, 0];
            if last {
                self.state = State::BlockDownloadEnd { crc, expected };
            } else {
                self.state = State::BlockDownloading {
                    sequence: 0,
                    crc,
                    expected,
                    last: false,
                };
            }
            self.out = Some(ack);
            return;
        }
        self.state = State::BlockDownloading {
            sequence,
            crc,
            expected,
            last,
        };
    }

    fn end_block_download(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        let State::BlockDownloadEnd { crc, expected } = self.state else {
            return self.abort(Abort::Command);
        };
        let unused = usize::from(request[0] >> 2 & 7);
        let Some(length) = self.length.checked_sub(unused) else {
            return self.abort(Abort::Length);
        };
        if length > N {
            return self.abort(Abort::TooLong);
        }
        self.length = length;
        if expected.is_some_and(|size| size != length) {
            return self.abort(Abort::Length);
        }
        if crc && crc16(0, &self.buffer[..length]) != u16::from_le_bytes([request[1], request[2]]) {
            return self.abort(Abort::Crc);
        }
        self.write(objects, [0xa1, 0, 0, 0, 0, 0, 0, 0]);
    }

    fn block_upload(&mut self, request: &[u8; 8], objects: &mut dyn Objects) {
        match (request[0] & 3, self.state) {
            (0, _) => {
                (self.index, self.sub) = multiplexer(request);
                self.state = State::Idle;
                let block = request[4];
                if !(1..=MAX_BLOCK).contains(&block) {
                    return self.abort(Abort::BlockSize);
                }
                let (index, sub) = (self.index, self.sub);
                match objects.read(index, sub, &mut self.buffer) {
                    Ok(length) => self.length = length,
                    Err(abort) => return self.abort(abort),
                }
                let crc = request[0] & 0x04 != 0;
                let mut response = header(0xc6, index, sub);
                response[4..].copy_from_slice(&(self.length as u32).to_le_bytes());
                self.out = Some(response);
                self.state = State::BlockUploadStarting { block, crc };
            }
            (3, State::BlockUploadStarting { block, crc }) => {
                self.state = State::BlockUploading {
                    block,
                    crc,
                    start: 0,
                    sent: 0,
                };
            }
            (2, State::BlockUploadWaiting { crc, start, sent, .. }) => {
                let acknowledged = request[1];
                let block = request[2];
                if acknowledged > sent {
                    return self.abort(Abort::Sequence);
                }
                if !(1..=MAX_BLOCK).contains(&block) {
                    return self.abort(Abort::BlockSize);
                }
                let start = (start + usize::from(acknowledged) * 7).min(self.length);
                if start == self.length {
                    let unused = (7 - self.length % 7) % 7;
                    let mut end = [0xc1 | (unused as u8) << 2, 0, 0, 0, 0, 0, 0, 0];
                    if crc {
                        end[1..3].copy_from_slice(&crc16(0, &self.buffer[..self.length]).to_le_bytes());
                    }
                    self.out = Some(end);
                    self.state = State::BlockUploadEnd;
                } else {
                    self.state = State::BlockUploading {
                        block,
                        crc,
                        start,
                        sent: 0,
                    };
                }
            }
            (1, State::BlockUploadEnd) => self.state = State::Idle,
            _ => self.abort(Abort::Command),
        }
    }
}

/// What a client's answer came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClientStep {
    /// Send this, and wait for the next answer.
    Send([u8; 8]),
    /// It's done: an upload's value is in `SdoClient::value`.
    Done,
    Aborted(u32),
    /// Not an answer to what's under way.
    Ignored,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClientState {
    Idle,
    Initiating { upload: bool },
    Downloading { toggle: bool, sent: usize },
    Uploading { toggle: bool },
}

/// A client, for expedited and segmented transfers to and from one server.
pub struct SdoClient<const N: usize = 256> {
    state: ClientState,
    index: u16,
    sub: u8,
    buffer: [u8; N],
    length: usize,
}

impl<const N: usize> Default for SdoClient<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> SdoClient<N> {
    pub const fn new() -> Self {
        Self {
            state: ClientState::Idle,
            index: 0,
            sub: 0,
            buffer: [0; N],
            length: 0,
        }
    }

    /// The value an upload brought.
    pub fn value(&self) -> &[u8] {
        &self.buffer[..self.length]
    }

    /// The first frame of writing `data` to a server's value, expedited if it's 4 bytes or fewer.
    pub fn download(&mut self, index: u16, sub: u8, data: &[u8]) -> Option<[u8; 8]> {
        if data.len() > N {
            return None;
        }
        (self.index, self.sub) = (index, sub);
        self.buffer[..data.len()].copy_from_slice(data);
        self.length = data.len();
        self.state = ClientState::Initiating { upload: false };
        if (1..=4).contains(&data.len()) {
            let mut frame = header(0x23 | ((4 - data.len()) as u8) << 2, index, sub);
            frame[4..4 + data.len()].copy_from_slice(data);
            return Some(frame);
        }
        let mut frame = header(0x21, index, sub);
        frame[4..].copy_from_slice(&(data.len() as u32).to_le_bytes());
        Some(frame)
    }

    /// The first frame of reading a server's value.
    pub fn upload(&mut self, index: u16, sub: u8) -> [u8; 8] {
        (self.index, self.sub) = (index, sub);
        self.length = 0;
        self.state = ClientState::Initiating { upload: true };
        header(0x40, index, sub)
    }

    fn next_segment(&mut self, toggle: bool, sent: usize) -> ClientStep {
        let count = (self.length - sent).min(7);
        let last = sent + count == self.length;
        let mut frame = [0; 8];
        frame[0] = u8::from(toggle) << 4 | ((7 - count) as u8) << 1 | u8::from(last);
        frame[1..1 + count].copy_from_slice(&self.buffer[sent..sent + count]);
        self.state = ClientState::Downloading {
            toggle,
            sent: sent + count,
        };
        ClientStep::Send(frame)
    }

    /// An answer from the server.
    pub fn on_response(&mut self, response: &[u8]) -> ClientStep {
        let Ok(response) = <&[u8; 8]>::try_from(response) else {
            return ClientStep::Ignored;
        };
        if response[0] == 0x80 {
            if self.state == ClientState::Idle || multiplexer(response) != (self.index, self.sub) {
                return ClientStep::Ignored;
            }
            self.state = ClientState::Idle;
            return ClientStep::Aborted(u32::from_le_bytes([response[4], response[5], response[6], response[7]]));
        }
        let (index, sub) = (self.index, self.sub);
        match (self.state, response[0] >> 5) {
            (ClientState::Initiating { upload: false }, 3) if multiplexer(response) == (index, sub) => {
                if self.length <= 4 {
                    self.state = ClientState::Idle;
                    return ClientStep::Done;
                }
                self.next_segment(false, 0)
            }
            (ClientState::Downloading { toggle, sent }, 1) if (response[0] & 0x10 != 0) == toggle => {
                if sent == self.length {
                    self.state = ClientState::Idle;
                    return ClientStep::Done;
                }
                self.next_segment(!toggle, sent)
            }
            (ClientState::Initiating { upload: true }, 2) if multiplexer(response) == (index, sub) => {
                if response[0] & 0x02 != 0 {
                    let length = if response[0] & 1 != 0 {
                        4 - usize::from(response[0] >> 2 & 3)
                    } else {
                        4
                    };
                    self.buffer[..length].copy_from_slice(&response[4..4 + length]);
                    self.length = length;
                    self.state = ClientState::Idle;
                    return ClientStep::Done;
                }
                self.state = ClientState::Uploading { toggle: false };
                ClientStep::Send([0x60, 0, 0, 0, 0, 0, 0, 0])
            }
            (ClientState::Uploading { toggle }, 0) if (response[0] & 0x10 != 0) == toggle => {
                let count = 7 - usize::from(response[0] >> 1 & 7);
                if self.length + count > N {
                    self.state = ClientState::Idle;
                    return ClientStep::Send(abort_frame(index, sub, Abort::TooLong.code()));
                }
                self.buffer[self.length..self.length + count].copy_from_slice(&response[1..1 + count]);
                self.length += count;
                if response[0] & 1 != 0 {
                    self.state = ClientState::Idle;
                    return ClientStep::Done;
                }
                self.state = ClientState::Uploading { toggle: !toggle };
                ClientStep::Send([0x60 | u8::from(!toggle) << 4, 0, 0, 0, 0, 0, 0, 0])
            }
            _ => ClientStep::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Values by index and subindex, with 0x2000 read only and 0x3000 finished later.
    struct Values {
        kept: Vec<((u16, u8), Vec<u8>)>,
    }

    impl Values {
        fn new() -> Self {
            Self {
                kept: [(0x1000, 0), (0x2000, 0), (0x2001, 0), (0x3000, 0)]
                    .into_iter()
                    .map(|key| (key, std::vec![0x11, 0x22, 0x33, 0x44]))
                    .collect(),
            }
        }

        fn at(&mut self, index: u16, sub: u8) -> Result<&mut Vec<u8>, Abort> {
            self.kept
                .iter_mut()
                .find(|(key, _)| *key == (index, sub))
                .map(|(_, value)| value)
                .ok_or(Abort::NoObject)
        }
    }

    impl Objects for Values {
        fn read(&mut self, index: u16, sub: u8, out: &mut [u8]) -> Result<usize, Abort> {
            let value = self.at(index, sub)?;
            out.get_mut(..value.len()).ok_or(Abort::TooLong)?.copy_from_slice(value);
            Ok(value.len())
        }

        fn may_write(&mut self, index: u16, sub: u8) -> Result<(), Abort> {
            self.at(index, sub)?;
            if index == 0x2000 { Err(Abort::ReadOnly) } else { Ok(()) }
        }

        fn write(&mut self, index: u16, sub: u8, data: &[u8]) -> Result<Written, Abort> {
            self.may_write(index, sub)?;
            *self.at(index, sub)? = data.to_vec();
            Ok(if index == 0x3000 { Written::Later } else { Written::Done })
        }
    }

    fn exchange(server: &mut SdoServer<1024>, values: &mut Values, request: [u8; 8]) -> Option<[u8; 8]> {
        server.on_request(&request, 0, values);
        server.take()
    }

    /// A client and the server, until it's done.
    fn run(
        client: &mut SdoClient<1024>,
        server: &mut SdoServer<1024>,
        values: &mut Values,
        first: [u8; 8],
    ) -> ClientStep {
        let mut request = first;
        for _ in 0..1000 {
            let response = exchange(server, values, request).expect("an answer");
            match client.on_response(&response) {
                ClientStep::Send(next) => request = next,
                other => return other,
            }
        }
        panic!("no end");
    }

    #[test]
    fn expedited_both_ways_as_cia_301_lays_them_out() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        // Write 2 bytes to 0x2001:00: 0x2b says expedited, sized, 2 bytes unused.
        let response = exchange(&mut server, &mut values, [0x2b, 0x01, 0x20, 0, 0xaa, 0xbb, 0, 0]);
        assert_eq!(response, Some([0x60, 0x01, 0x20, 0, 0, 0, 0, 0]));
        assert_eq!(values.at(0x2001, 0).unwrap(), &[0xaa, 0xbb]);
        // And read it back: 0x4b, likewise.
        let response = exchange(&mut server, &mut values, [0x40, 0x01, 0x20, 0, 0, 0, 0, 0]);
        assert_eq!(response, Some([0x4b, 0x01, 0x20, 0, 0xaa, 0xbb, 0, 0]));
    }

    #[test]
    fn segmented_both_ways() {
        let mut server = SdoServer::<1024>::default();
        let mut client = SdoClient::<1024>::new();
        let mut values = Values::new();
        let data: Vec<u8> = (0..100).collect();
        let first = client.download(0x2001, 0, &data).unwrap();
        assert_eq!(first, [0x21, 0x01, 0x20, 0, 100, 0, 0, 0]);
        assert_eq!(run(&mut client, &mut server, &mut values, first), ClientStep::Done);
        assert_eq!(values.at(0x2001, 0).unwrap(), &data);
        let first = client.upload(0x2001, 0);
        assert_eq!(run(&mut client, &mut server, &mut values, first), ClientStep::Done);
        assert_eq!(client.value(), &data[..]);
        assert!(server.is_idle());
    }

    #[test]
    fn a_toggle_not_alternated_is_aborted() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        exchange(&mut server, &mut values, [0x21, 0x01, 0x20, 0, 14, 0, 0, 0]).unwrap();
        assert_eq!(
            exchange(&mut server, &mut values, [0x00, 1, 2, 3, 4, 5, 6, 7]).unwrap()[0],
            0x20
        );
        let abort = exchange(&mut server, &mut values, [0x01, 1, 2, 3, 4, 5, 6, 7]).unwrap();
        assert_eq!(abort, abort_frame(0x2001, 0, Abort::Toggle.code()));
        assert!(server.is_idle());
    }

    #[test]
    fn an_upload_segments_toggle_not_alternated_is_aborted() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        *values.at(0x2001, 0).unwrap() = (0..20).collect();
        assert_eq!(
            exchange(&mut server, &mut values, [0x40, 0x01, 0x20, 0, 0, 0, 0, 0]).unwrap()[0],
            0x41
        );
        assert_eq!(
            exchange(&mut server, &mut values, [0x60, 0, 0, 0, 0, 0, 0, 0]).unwrap()[0],
            0x00
        );
        let abort = exchange(&mut server, &mut values, [0x60, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x2001, 0, Abort::Toggle.code()));
        assert!(server.is_idle());
    }

    #[test]
    fn a_segment_with_nothing_under_way_is_aborted() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        let abort = exchange(&mut server, &mut values, [0x60, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(&abort[4..], &Abort::Command.code().to_le_bytes());
        let abort = exchange(&mut server, &mut values, [0x00, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(&abort[4..], &Abort::Command.code().to_le_bytes());
    }

    #[test]
    fn a_length_other_than_said_is_aborted() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        exchange(&mut server, &mut values, [0x21, 0x01, 0x20, 0, 9, 0, 0, 0]).unwrap();
        exchange(&mut server, &mut values, [0x00, 1, 2, 3, 4, 5, 6, 7]).unwrap();
        // The last, with 6 unused: 8 in all, not 9.
        let abort = exchange(&mut server, &mut values, [0x1d, 8, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(&abort[4..], &Abort::Length.code().to_le_bytes());
        assert_eq!(
            values.at(0x2001, 0).unwrap(),
            &[0x11, 0x22, 0x33, 0x44],
            "nothing written"
        );
    }

    #[test]
    fn refusals_are_the_objects() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        let abort = exchange(&mut server, &mut values, [0x2f, 0x00, 0x20, 0, 1, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x2000, 0, Abort::ReadOnly.code()));
        let abort = exchange(&mut server, &mut values, [0x40, 0x00, 0x50, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x5000, 0, Abort::NoObject.code()));
        // Segmented, refused before any segment.
        let abort = exchange(&mut server, &mut values, [0x21, 0x00, 0x20, 0, 9, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x2000, 0, Abort::ReadOnly.code()));
        let abort = exchange(&mut server, &mut values, [0x21, 0x01, 0x20, 0, 0, 8, 0, 0]).unwrap();
        assert_eq!(
            abort,
            abort_frame(0x2001, 0, Abort::TooLong.code()),
            "more than it can hold"
        );
    }

    #[test]
    fn a_client_left_too_long_is_given_up_on() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        server.on_request(&[0x21, 0x01, 0x20, 0, 9, 0, 0, 0], 100, &mut values);
        server.take().unwrap();
        server.poll(100 + SDO_TIMEOUT_MS - 1);
        assert_eq!(server.take(), None);
        server.poll(100 + SDO_TIMEOUT_MS);
        assert_eq!(server.take(), Some(abort_frame(0x2001, 0, Abort::Timeout.code())));
        assert!(server.is_idle());
    }

    #[test]
    fn a_write_finished_later_is_answered_then() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        assert_eq!(
            exchange(&mut server, &mut values, [0x23, 0x00, 0x30, 0, 1, 2, 3, 4]),
            None
        );
        server.finish(Ok(()));
        assert_eq!(server.take(), Some([0x60, 0x00, 0x30, 0, 0, 0, 0, 0]));
        assert_eq!(
            exchange(&mut server, &mut values, [0x23, 0x00, 0x30, 0, 1, 2, 3, 4]),
            None
        );
        server.finish(Err(Abort::Store));
        assert_eq!(server.take(), Some(abort_frame(0x3000, 0, Abort::Store.code())));
    }

    fn block_download(
        server: &mut SdoServer<1024>,
        values: &mut Values,
        data: &[u8],
        drop: Option<usize>,
        crc: u16,
    ) -> [u8; 8] {
        let mut request = header(0xc6, 0x2001, 0);
        request[4..].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let response = exchange(server, values, request).unwrap();
        assert_eq!(response[..4], [0xa4, 0x01, 0x20, 0]);
        let block = response[4];
        let segments: Vec<&[u8]> = data.chunks(7).collect();
        let mut next = 0;
        let mut dropped = false;
        while next < segments.len() {
            let mut acked = None;
            for sequence in 1..=block {
                let at = next + usize::from(sequence) - 1;
                if at >= segments.len() {
                    break;
                }
                let mut frame = [0; 8];
                frame[0] = sequence | if at + 1 == segments.len() { 0x80 } else { 0 };
                frame[1..1 + segments[at].len()].copy_from_slice(segments[at]);
                if drop == Some(at) && !dropped {
                    dropped = true;
                    continue;
                }
                server.on_request(&frame, 0, values);
                if let Some(ack) = server.take() {
                    assert_eq!(ack[0], 0xa2);
                    acked = Some(ack[1]);
                    break;
                }
            }
            let acked = acked.expect("the block's last is acknowledged");
            next += usize::from(acked);
        }
        let unused = (7 - data.len() % 7) % 7;
        let mut end = [0xc1 | (unused as u8) << 2, 0, 0, 0, 0, 0, 0, 0];
        end[1..3].copy_from_slice(&crc.to_le_bytes());
        exchange(server, values, end).unwrap()
    }

    #[test]
    fn block_download_with_a_crc_and_a_segment_lost() {
        let mut server = SdoServer::<1024>::new(4);
        let mut values = Values::new();
        let data: Vec<u8> = (0..200u32).map(|x| (x * 7) as u8).collect();
        let crc = crc16(0, &data);
        assert_eq!(
            block_download(&mut server, &mut values, &data, None, crc),
            [0xa1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(values.at(0x2001, 0).unwrap(), &data);
        values.at(0x2001, 0).unwrap().clear();
        assert_eq!(
            block_download(&mut server, &mut values, &data, Some(9), crc),
            [0xa1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(values.at(0x2001, 0).unwrap(), &data, "what was lost was sent again");
        values.at(0x2001, 0).unwrap().clear();
        let abort = block_download(&mut server, &mut values, &data, None, crc ^ 1);
        assert_eq!(abort, abort_frame(0x2001, 0, Abort::Crc.code()));
        assert!(values.at(0x2001, 0).unwrap().is_empty());
    }

    #[test]
    fn block_upload_with_a_segment_lost() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        let data: Vec<u8> = (0..100u8).collect();
        *values.at(0x2001, 0).unwrap() = data.clone();
        let response = exchange(&mut server, &mut values, [0xa4, 0x01, 0x20, 0, 5, 0, 0, 0]).unwrap();
        assert_eq!(response, [0xc6, 0x01, 0x20, 0, 100, 0, 0, 0]);
        server.on_request(&[0xa3, 0, 0, 0, 0, 0, 0, 0], 0, &mut values);
        let mut got = Vec::new();
        let mut first_block = true;
        loop {
            let mut frames = Vec::new();
            while let Some(frame) = server.take() {
                frames.push(frame);
            }
            if frames[0][0] & 0xe3 == 0xc1 {
                let unused = usize::from(frames[0][0] >> 2 & 7);
                got.truncate(got.len() - unused);
                assert_eq!(u16::from_le_bytes([frames[0][1], frames[0][2]]), crc16(0, &got));
                break;
            }
            // The first block's third segment goes missing, and so it's acknowledged to the second.
            let keep = if first_block { 2 } else { frames.len() };
            first_block = false;
            for frame in &frames[..keep] {
                got.extend_from_slice(&frame[1..]);
            }
            server.on_request(&[0xa2, keep as u8, 5, 0, 0, 0, 0, 0], 0, &mut values);
        }
        assert_eq!(got, data);
        server.on_request(&[0xa1, 0, 0, 0, 0, 0, 0, 0], 0, &mut values);
        assert!(server.is_idle());
    }

    #[test]
    fn a_block_size_out_of_range_is_aborted() {
        let mut server = SdoServer::<1024>::default();
        let mut values = Values::new();
        let abort = exchange(&mut server, &mut values, [0xa4, 0x01, 0x20, 0, 128, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x2001, 0, Abort::BlockSize.code()));
        let abort = exchange(&mut server, &mut values, [0xa4, 0x01, 0x20, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(abort, abort_frame(0x2001, 0, Abort::BlockSize.code()));
    }

    #[test]
    fn the_crc_is_ccitts() {
        // CRC-16/XMODEM's check value.
        assert_eq!(crc16(0, b"123456789"), 0x31c3);
    }
}
