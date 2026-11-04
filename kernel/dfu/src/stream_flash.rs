//! Writing a stream of bytes into flash as they come, in pieces of any size, as Zephyr's `stream_flash`
//! with `STREAM_FLASH_ERASE`: each sector is erased just before the first write into it, and what's short
//! of a whole write unit waits in a buffer until more comes or it's finished, padded with 0xff.

use hermes_kcore::storage::{Flash, StorageError};

/// The stream's state. The flash is passed to each call, so that it can be used for other things between.
pub struct StreamFlash<const BUFFER: usize> {
    buffer: [u8; BUFFER],
    filled: usize,
    /// Where the buffer goes when it's written.
    at: usize,
    /// Everything below this has been erased by the stream.
    erased_to: usize,
    /// No byte goes at or past this.
    limit: usize,
}

impl<const BUFFER: usize> StreamFlash<BUFFER> {
    /// A stream from the start of `flash`, going no further than `limit`. The buffer has to be whole write
    /// units of the flash.
    pub fn new<F: Flash>(flash: &F, limit: usize) -> Result<Self, StorageError> {
        let geometry = flash.geometry();
        if BUFFER == 0 || !BUFFER.is_multiple_of(geometry.write_size) || limit > geometry.size {
            return Err(StorageError::Misaligned);
        }
        Ok(Self {
            buffer: [0xff; BUFFER],
            filled: 0,
            at: 0,
            erased_to: 0,
            limit,
        })
    }

    /// How many bytes have been taken.
    pub fn written(&self) -> usize {
        self.at + self.filled
    }

    fn put<F: Flash>(&mut self, flash: &mut F, length: usize) -> Result<(), StorageError> {
        let erase = flash.geometry().erase_size;
        while self.erased_to < self.at + length {
            flash.erase(self.erased_to, erase)?;
            self.erased_to += erase;
        }
        flash.write(self.at, &self.buffer[..length])?;
        self.at += length;
        self.filled = 0;
        self.buffer.fill(0xff);
        Ok(())
    }

    /// Takes more of the stream.
    pub fn write<F: Flash>(&mut self, flash: &mut F, mut data: &[u8]) -> Result<(), StorageError> {
        if self.written() + data.len() > self.limit {
            return Err(StorageError::OutOfRange);
        }
        while !data.is_empty() {
            let take = data.len().min(BUFFER - self.filled);
            self.buffer[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == BUFFER {
                self.put(flash, BUFFER)?;
            }
        }
        Ok(())
    }

    /// Writes what's left in the buffer, padded to a whole unit with 0xff.
    pub fn flush<F: Flash>(&mut self, flash: &mut F) -> Result<(), StorageError> {
        if self.filled == 0 {
            return Ok(());
        }
        let length = self.filled.next_multiple_of(flash.geometry().write_size);
        let written = self.written();
        self.put(flash, length)?;
        // The padding isn't part of what was written.
        self.at = written;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use hermes_kcore::storage::sim::SimFlash;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn pieces_of_any_size_end_up_in_order() {
        let mut flash = SimFlash::new(vec![0; 8192], 1024, 8);
        flash.write(0, &[0; 8192]).unwrap();
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        let mut stream = StreamFlash::<64>::new(&flash, 6000).unwrap();
        let mut at = 0;
        for size in [1, 3, 64, 100, 7, 1000].iter().cycle() {
            let end = (at + size).min(data.len());
            stream.write(&mut flash, &data[at..end]).unwrap();
            at = end;
            if at == data.len() {
                break;
            }
        }
        stream.flush(&mut flash).unwrap();
        assert_eq!(stream.written(), 5000);
        let mut back = vec![0; 8192];
        flash.read(0, &mut back).unwrap();
        assert_eq!(back[..5000], data[..]);
        // Padding, and then the sector that held old data but wasn't reached, as it was.
        assert!(back[5000..5120].iter().all(|byte| *byte == 0xff));
        assert!(back[5120..].iter().all(|byte| *byte == 0));
        assert_eq!(flash.erases, 5);
    }

    #[test]
    fn it_stops_at_its_limit() {
        let mut flash = SimFlash::new(vec![0; 4096], 1024, 4);
        let mut stream = StreamFlash::<16>::new(&flash, 100).unwrap();
        stream.write(&mut flash, &[1; 100]).unwrap();
        assert_eq!(stream.write(&mut flash, &[1]), Err(StorageError::OutOfRange));
        assert!(StreamFlash::<6>::new(&flash, 100).is_err());
        assert!(StreamFlash::<16>::new(&flash, 5000).is_err());
    }
}
