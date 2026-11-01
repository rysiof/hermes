//! Battery-backed RAM, as Zephyr's `bbram` class has it: a few bytes that survive what RAM doesn't.

/// Why a BBRAM request failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BbramError {
    OutOfRange,
}

/// BBRAM. A device of this class has `&'static dyn Bbram` as its `api`.
pub trait Bbram: Sync {
    fn size(&self) -> usize;
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), BbramError>;
    fn write(&self, offset: usize, data: &[u8]) -> Result<(), BbramError>;
    /// Whether what's in it can't be trusted, as the battery went: asked once, and forgotten.
    fn check_invalid(&self) -> bool;
}

/// Whether this much from there is inside.
pub fn check(size: usize, offset: usize, length: usize) -> Result<(), BbramError> {
    if offset.checked_add(length).is_none_or(|end| end > size) {
        return Err(BbramError::OutOfRange);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_is_inside() {
        assert_eq!(check(4, 0, 4), Ok(()));
        assert_eq!(check(4, 4, 0), Ok(()));
        assert_eq!(check(4, 1, 4), Err(BbramError::OutOfRange));
        assert_eq!(check(4, usize::MAX, 2), Err(BbramError::OutOfRange));
    }
}
