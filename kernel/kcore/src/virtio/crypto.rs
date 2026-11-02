//! Encryption by virtio's crypto device, with one queue for data and one for control. Each request is a
//! chain of what it says, what it's on, and where the answer goes, and everything's a copy through shared
//! memory. Sessions are the device's: all this keeps is their numbers.

use super::queue::{Buffer, SplitQueue, rings_size};
use super::{DEVICE_CRYPTO, SharedMemory, Transport, VirtioError, add_queue, begin, finish, read_config, wait_used};
use crate::crypto::{Algorithm, CryptoError, Direction, Session, check_operation, key_is_valid};

const DATA_QUEUE: u16 = 0;
const CONTROL_QUEUE: u16 = 1;
const QUEUE_SIZE: usize = 8;

const REQUEST_AT: usize = rings_size(QUEUE_SIZE) * 2;
const REQUEST_SIZE: usize = 72;
const KEY_AT: usize = REQUEST_AT + REQUEST_SIZE.next_multiple_of(16);
const KEY_SIZE: usize = 32;
const IV_AT: usize = KEY_AT + KEY_SIZE;
const IV_SIZE: usize = 16;
const ANSWER_AT: usize = IV_AT + IV_SIZE;
const ANSWER_SIZE: usize = 16;
const DATA_AT: usize = (ANSWER_AT + ANSWER_SIZE).next_multiple_of(64);
/// The most in one request, each way.
pub const MAX_DATA: usize = 4096;
const RESULT_AT: usize = DATA_AT + MAX_DATA;
/// How much shared memory one needs.
pub const MEMORY: usize = RESULT_AT + MAX_DATA;

const CONFIG_STATUS: usize = 0;
const CONFIG_MAX_QUEUES: usize = 4;
const CONFIG_SERVICES: usize = 8;
const CONFIG_CIPHER_L: usize = 12;
const STATUS_READY: u32 = 1;
const SERVICE_CIPHER: u32 = 0;

const OP_ENCRYPT: u32 = SERVICE_CIPHER << 8;
const OP_DECRYPT: u32 = SERVICE_CIPHER << 8 | 1;
const OP_CREATE_SESSION: u32 = SERVICE_CIPHER << 8 | 2;
const OP_DESTROY_SESSION: u32 = SERVICE_CIPHER << 8 | 3;
const SYM_OP_CIPHER: u32 = 1;
const DIRECTION_ENCRYPT: u32 = 1;
const DIRECTION_DECRYPT: u32 = 2;
const STATUS_OK: u32 = 0;

const fn algorithm_code(algorithm: Algorithm) -> u32 {
    match algorithm {
        Algorithm::AesEcb => 2,
        Algorithm::AesCbc => 3,
        Algorithm::AesCtr => 4,
    }
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// 16 bytes of header, then what's being asked in the rest.
fn create_session_request(algorithm: Algorithm, direction: Direction, key_size: usize) -> [u8; REQUEST_SIZE] {
    let mut bytes = [0; REQUEST_SIZE];
    put(&mut bytes, 0, OP_CREATE_SESSION);
    put(&mut bytes, 4, algorithm_code(algorithm));
    put(&mut bytes, 16, algorithm_code(algorithm));
    put(&mut bytes, 20, key_size as u32);
    let op = if direction == Direction::Encrypt {
        DIRECTION_ENCRYPT
    } else {
        DIRECTION_DECRYPT
    };
    put(&mut bytes, 24, op);
    put(&mut bytes, 16 + 48, SYM_OP_CIPHER);
    bytes
}

fn destroy_session_request(session: &Session) -> [u8; REQUEST_SIZE] {
    let mut bytes = [0; REQUEST_SIZE];
    put(&mut bytes, 0, OP_DESTROY_SESSION);
    put(&mut bytes, 4, algorithm_code(session.algorithm));
    bytes[16..24].copy_from_slice(&session.id.to_le_bytes());
    bytes
}

/// 24 bytes of header, with the session in it, then lengths of what follows.
fn data_request(session: &Session, iv_len: usize, length: usize) -> [u8; REQUEST_SIZE] {
    let mut bytes = [0; REQUEST_SIZE];
    let op = if session.direction == Direction::Encrypt {
        OP_ENCRYPT
    } else {
        OP_DECRYPT
    };
    put(&mut bytes, 0, op);
    put(&mut bytes, 4, algorithm_code(session.algorithm));
    bytes[8..16].copy_from_slice(&session.id.to_le_bytes());
    put(&mut bytes, 24, iv_len as u32);
    put(&mut bytes, 28, length as u32);
    put(&mut bytes, 32, length as u32);
    put(&mut bytes, 24 + 40, SYM_OP_CIPHER);
    bytes
}

pub struct VirtioCrypto<T, M> {
    transport: T,
    memory: M,
    data: SplitQueue<QUEUE_SIZE>,
    control: SplitQueue<QUEUE_SIZE>,
    ciphers: u32,
}

impl<T: Transport, M: SharedMemory> VirtioCrypto<T, M> {
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_CRYPTO {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        begin(&mut transport, 0)?;
        let (status, queues, services, ciphers) = read_config(&transport, |transport| {
            (
                transport.config32(CONFIG_STATUS),
                transport.config32(CONFIG_MAX_QUEUES),
                transport.config32(CONFIG_SERVICES),
                transport.config32(CONFIG_CIPHER_L),
            )
        })?;
        // One data queue, and the control queue's after however many of those there are.
        if status & STATUS_READY == 0 || queues != 1 || services & 1 << SERVICE_CIPHER == 0 {
            return Err(VirtioError::Device);
        }
        let data = add_queue(&mut transport, &mut memory, DATA_QUEUE, 0)?;
        let control = add_queue(&mut transport, &mut memory, CONTROL_QUEUE, rings_size(QUEUE_SIZE))?;
        finish(&mut transport);
        Ok(Self {
            transport,
            memory,
            data,
            control,
            ciphers,
        })
    }

    /// Whether the device says it can.
    pub fn supports(&self, algorithm: Algorithm) -> bool {
        self.ciphers & 1 << algorithm_code(algorithm) != 0
    }

    fn round_trip(&mut self, queue_index: u16, buffers: &[Buffer]) -> Result<(), CryptoError> {
        let queue = if queue_index == CONTROL_QUEUE {
            &mut self.control
        } else {
            &mut self.data
        };
        queue.add(&mut self.memory, buffers).map_err(|_| CryptoError::Device)?;
        if queue.should_notify(&self.memory) {
            self.transport.notify(queue_index);
        }
        wait_used::<T, M, QUEUE_SIZE>(queue, &self.memory).map_err(|_| CryptoError::Device)?;
        Ok(())
    }

    pub fn begin_session(
        &mut self,
        algorithm: Algorithm,
        direction: Direction,
        key: &[u8],
    ) -> Result<Session, CryptoError> {
        if !self.supports(algorithm) {
            return Err(CryptoError::NotSupported);
        }
        if !key_is_valid(key) {
            return Err(CryptoError::InvalidKey);
        }
        self.memory
            .write(REQUEST_AT, &create_session_request(algorithm, direction, key.len()));
        self.memory.write(KEY_AT, key);
        self.memory.write(ANSWER_AT, &[0; ANSWER_SIZE]);
        let buffers = [
            Buffer {
                offset: REQUEST_AT,
                len: REQUEST_SIZE as u32,
                device_writes: false,
            },
            Buffer {
                offset: KEY_AT,
                len: key.len() as u32,
                device_writes: false,
            },
            Buffer {
                offset: ANSWER_AT,
                len: ANSWER_SIZE as u32,
                device_writes: true,
            },
        ];
        let result = self.round_trip(CONTROL_QUEUE, &buffers);
        // A key's not left lying about in memory that isn't needed any more.
        self.memory.write(KEY_AT, &[0; KEY_SIZE]);
        result?;
        let mut answer = [0; ANSWER_SIZE];
        self.memory.read(ANSWER_AT, &mut answer);
        let status = u32::from_le_bytes([answer[8], answer[9], answer[10], answer[11]]);
        if status != STATUS_OK {
            return Err(CryptoError::Device);
        }
        Ok(Session {
            id: u64::from_le_bytes([
                answer[0], answer[1], answer[2], answer[3], answer[4], answer[5], answer[6], answer[7],
            ]),
            algorithm,
            direction,
        })
    }

    pub fn end_session(&mut self, session: Session) -> Result<(), CryptoError> {
        self.memory.write(REQUEST_AT, &destroy_session_request(&session));
        self.memory.write(ANSWER_AT, &[0xff; ANSWER_SIZE]);
        let buffers = [
            Buffer {
                offset: REQUEST_AT,
                len: REQUEST_SIZE as u32,
                device_writes: false,
            },
            Buffer {
                offset: ANSWER_AT,
                len: 1,
                device_writes: true,
            },
        ];
        self.round_trip(CONTROL_QUEUE, &buffers)?;
        let mut status = [0];
        self.memory.read(ANSWER_AT, &mut status);
        if u32::from(status[0]) != STATUS_OK {
            return Err(CryptoError::NoSession);
        }
        Ok(())
    }

    pub fn run(&mut self, session: &Session, iv: &[u8], input: &[u8], output: &mut [u8]) -> Result<(), CryptoError> {
        check_operation(session.algorithm, iv, input, output)?;
        if input.len() > MAX_DATA {
            return Err(CryptoError::TooLong);
        }
        self.memory
            .write(REQUEST_AT, &data_request(session, iv.len(), input.len()));
        self.memory.write(IV_AT, iv);
        self.memory.write(DATA_AT, input);
        // Its status starts out as not having worked, for a device that never answers it.
        self.memory.write(ANSWER_AT, &[0xff]);
        self.memory.write(RESULT_AT, &[0; MAX_DATA][..input.len()]);
        let request = Buffer {
            offset: REQUEST_AT,
            len: REQUEST_SIZE as u32,
            device_writes: false,
        };
        let iv_buffer = Buffer {
            offset: IV_AT,
            len: iv.len() as u32,
            device_writes: false,
        };
        let source = Buffer {
            offset: DATA_AT,
            len: input.len() as u32,
            device_writes: false,
        };
        let destination = Buffer {
            offset: RESULT_AT,
            len: input.len() as u32,
            device_writes: true,
        };
        let status = Buffer {
            offset: ANSWER_AT,
            len: 1,
            device_writes: true,
        };
        if iv.is_empty() {
            self.round_trip(DATA_QUEUE, &[request, source, destination, status])?;
        } else {
            self.round_trip(DATA_QUEUE, &[request, iv_buffer, source, destination, status])?;
        }
        let mut answer = [0];
        self.memory.read(ANSWER_AT, &mut answer);
        if u32::from(answer[0]) != STATUS_OK {
            return Err(CryptoError::Device);
        }
        self.memory.read(RESULT_AT, output);
        self.memory.write(DATA_AT, &[0; MAX_DATA][..input.len()]);
        self.memory.write(RESULT_AT, &[0; MAX_DATA][..input.len()]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creating_a_session_is_laid_out_as_the_specification_has_it() {
        let bytes = create_session_request(Algorithm::AesCbc, Direction::Decrypt, 32);
        assert_eq!(&bytes[0..4], &2u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &3u32.to_le_bytes());
        assert_eq!(&bytes[20..24], &32u32.to_le_bytes());
        assert_eq!(&bytes[24..28], &2u32.to_le_bytes());
        assert_eq!(&bytes[64..68], &1u32.to_le_bytes());
    }

    #[test]
    fn a_data_request_says_which_way_it_goes() {
        // QEMU's goes by the session's direction and ignores this, so it's only checked here.
        let session = Session {
            id: 1,
            algorithm: Algorithm::AesCbc,
            direction: Direction::Decrypt,
        };
        assert_eq!(&data_request(&session, 16, 16)[0..4], &1u32.to_le_bytes());
    }

    #[test]
    fn a_data_request_says_its_session_and_lengths() {
        let session = Session {
            id: 0x0102_0304_0506_0708,
            algorithm: Algorithm::AesCtr,
            direction: Direction::Encrypt,
        };
        let bytes = data_request(&session, 16, 64);
        assert_eq!(&bytes[0..4], &0u32.to_le_bytes());
        assert_eq!(&bytes[4..8], &4u32.to_le_bytes());
        assert_eq!(&bytes[8..16], &0x0102_0304_0506_0708u64.to_le_bytes());
        assert_eq!(&bytes[24..28], &16u32.to_le_bytes());
        assert_eq!(&bytes[28..32], &64u32.to_le_bytes());
        assert_eq!(&bytes[32..36], &64u32.to_le_bytes());
        assert_eq!(&bytes[64..68], &1u32.to_le_bytes());
    }
}
