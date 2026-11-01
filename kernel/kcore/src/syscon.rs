//! A block of registers that many drivers share, as Zephyr's `syscon`.

/// Why a request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SysconError {
    OutOfRange,
    /// Not on a register.
    NotAligned,
}

/// A device of this class has `&'static dyn Syscon` as its `api`.
pub trait Syscon: Sync {
    fn size(&self) -> usize;
    fn read(&self, offset: usize) -> Result<u32, SysconError>;
    fn write(&self, offset: usize, value: u32) -> Result<(), SysconError>;
    /// Only the bits in `mask` change, and it's one step with nothing else getting in the middle.
    fn update(&self, offset: usize, mask: u32, value: u32) -> Result<(), SysconError>;
}

pub fn check(size: usize, offset: usize) -> Result<(), SysconError> {
    if !offset.is_multiple_of(4) {
        return Err(SysconError::NotAligned);
    }
    if offset.checked_add(4).is_none_or(|end| end > size) {
        return Err(SysconError::OutOfRange);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registers_inside_it_are_there() {
        assert_eq!(check(8, 4), Ok(()));
        assert_eq!(check(8, 8), Err(SysconError::OutOfRange));
        assert_eq!(check(8, 2), Err(SysconError::NotAligned));
    }
}
