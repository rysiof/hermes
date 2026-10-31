//! A piece of a flash device that looks like a whole one, as Zephyr's flash map gives out. Whatever
//! uses it can't reach outside it, however wrong it goes.

use super::{Flash, FlashGeometry, StorageError, check_range};

/// Flash limited to `size` bytes from `start`.
pub struct Partition<F: Flash> {
    flash: F,
    start: usize,
    size: usize,
    read_only: bool,
}

impl<F: Flash> Partition<F> {
    /// It has to be whole erase blocks of the flash, and inside it.
    pub fn new(flash: F, start: usize, size: usize, read_only: bool) -> Result<Self, StorageError> {
        let geometry = flash.geometry();
        check_range(start, size, geometry.size)?;
        if !start.is_multiple_of(geometry.erase_size) || !size.is_multiple_of(geometry.erase_size) {
            return Err(StorageError::Misaligned);
        }
        Ok(Self {
            flash,
            start,
            size,
            read_only,
        })
    }

    /// Gives the flash back.
    pub fn into_flash(self) -> F {
        self.flash
    }
}

impl<F: Flash> Flash for Partition<F> {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.size,
            ..self.flash.geometry()
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_range(offset, buffer.len(), self.size)?;
        self.flash.read(self.start + offset, buffer)
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        if self.read_only {
            return Err(StorageError::ReadOnly);
        }
        check_range(offset, data.len(), self.size)?;
        self.flash.write(self.start + offset, data)
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        if self.read_only {
            return Err(StorageError::ReadOnly);
        }
        check_range(offset, length, self.size)?;
        self.flash.erase(self.start + offset, length)
    }
}

#[cfg(test)]
mod tests {
    use super::super::sim::SimFlash;
    use super::*;
    use crate::testutil::Rng;
    use std::vec;

    const ERASE: usize = 256;

    fn flash(memory: &mut [u8]) -> SimFlash<&mut [u8]> {
        SimFlash::new(memory, ERASE, 4)
    }

    #[test]
    fn it_has_to_be_whole_erase_blocks_inside_the_flash() {
        let mut memory = vec![0; 4 * ERASE];
        let check = |memory: &mut [u8], start, size| Partition::new(flash(memory), start, size, false).map(|_| ());
        assert_eq!(check(&mut memory, 0, 4 * ERASE), Ok(()));
        assert_eq!(check(&mut memory, ERASE, ERASE), Ok(()));
        assert_eq!(check(&mut memory, ERASE, 4 * ERASE), Err(StorageError::OutOfRange));
        assert_eq!(check(&mut memory, usize::MAX, ERASE), Err(StorageError::OutOfRange));
        assert_eq!(check(&mut memory, 1, ERASE), Err(StorageError::Misaligned));
        assert_eq!(check(&mut memory, 0, 100), Err(StorageError::Misaligned));
    }

    #[test]
    fn it_looks_like_a_flash_of_its_own_size() {
        let mut memory = vec![0; 4 * ERASE];
        let mut part = Partition::new(flash(&mut memory), ERASE, 2 * ERASE, false).unwrap();
        assert_eq!(
            part.geometry(),
            FlashGeometry {
                size: 2 * ERASE,
                erase_size: ERASE,
                write_size: 4
            }
        );
        part.write(0, &[1, 2, 3, 4]).unwrap();
        let mut back = [0; 4];
        part.read(0, &mut back).unwrap();
        assert_eq!(back, [1, 2, 3, 4]);
        drop(part);
        assert_eq!(
            memory[ERASE..ERASE + 4],
            [1, 2, 3, 4],
            "it's where it should be in the flash"
        );
        assert_eq!(memory[..ERASE], [0xff; ERASE], "and the one before is untouched");
    }

    #[test]
    fn it_cant_reach_outside_itself_in_any_way() {
        let mut memory = vec![0; 4 * ERASE];
        let mut part = Partition::new(flash(&mut memory), ERASE, ERASE, false).unwrap();
        let mut buffer = [0; 4];
        assert_eq!(part.read(ERASE, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(part.read(ERASE - 3, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(part.read(usize::MAX, &mut buffer), Err(StorageError::OutOfRange));
        assert_eq!(part.write(ERASE, &[0; 4]), Err(StorageError::OutOfRange));
        assert_eq!(part.write(usize::MAX - 1, &[0; 4]), Err(StorageError::OutOfRange));
        assert_eq!(part.erase(ERASE, ERASE), Err(StorageError::OutOfRange));
        assert_eq!(part.erase(0, 2 * ERASE), Err(StorageError::OutOfRange));
        drop(part);
        assert!(memory.iter().all(|byte| *byte == 0xff));
    }

    #[test]
    fn read_only_means_it() {
        let mut memory = vec![0; 2 * ERASE];
        let mut whole = flash(&mut memory);
        whole.write(0, &[7, 7, 7, 7]).unwrap();
        let mut part = Partition::new(whole, 0, ERASE, true).unwrap();
        assert_eq!(part.write(4, &[0; 4]), Err(StorageError::ReadOnly));
        assert_eq!(part.erase(0, ERASE), Err(StorageError::ReadOnly));
        let mut back = [0; 4];
        part.read(0, &mut back).unwrap();
        assert_eq!(back, [7, 7, 7, 7]);
    }

    #[test]
    fn random_operations_stay_inside_and_match_a_plain_copy() {
        let mut rng = Rng::new(21);
        for _ in 0..200 {
            let mut memory = vec![0; 8 * ERASE];
            let start = rng.below(4) as usize * ERASE;
            let size = (1 + rng.below(3) as usize) * ERASE;
            let mut part = Partition::new(flash(&mut memory), start, size, false).unwrap();
            let mut model = vec![0xff; size];
            for _ in 0..200 {
                let offset = rng.below(size as u64 + 16) as usize;
                match rng.below(3) {
                    0 => {
                        let length = rng.below(16) as usize;
                        let mut back = vec![0; length];
                        let result = part.read(offset, &mut back);
                        if offset + length <= size {
                            result.unwrap();
                            assert_eq!(back, model[offset..offset + length]);
                        } else {
                            assert_eq!(result, Err(StorageError::OutOfRange));
                        }
                    }
                    1 => {
                        let offset = offset & !3;
                        let data = [rng.next() as u8 & 0xf0; 4];
                        let result = part.write(offset, &data);
                        if offset + 4 > size {
                            assert_eq!(result, Err(StorageError::OutOfRange));
                        } else if data
                            .iter()
                            .zip(&model[offset..offset + 4])
                            .any(|(new, old)| new & !old != 0)
                        {
                            assert_eq!(result, Err(StorageError::NotErased));
                        } else {
                            result.unwrap();
                            model[offset..offset + 4].copy_from_slice(&data);
                        }
                    }
                    _ => {
                        let block = offset / ERASE;
                        let result = part.erase(block * ERASE, ERASE);
                        if (block + 1) * ERASE <= size {
                            result.unwrap();
                            model[block * ERASE..(block + 1) * ERASE].fill(0xff);
                        } else {
                            assert_eq!(result, Err(StorageError::OutOfRange));
                        }
                    }
                }
            }
            drop(part);
            assert_eq!(memory[start..start + size], model[..]);
            assert!(memory[..start].iter().all(|byte| *byte == 0xff));
            assert!(memory[start + size..].iter().all(|byte| *byte == 0xff));
        }
    }
}
