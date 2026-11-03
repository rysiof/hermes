//! Where reads that ask for it get their memory: Zephyr's RTIO mempool, as blocks of one size, a
//! run of which goes to each read when it starts. The memory itself is the kernel's: this only says
//! which blocks are whose.

use crate::mem_blocks::Blocks;

/// A run of a pool's blocks, holding what one read brought. It can't be copied, so that each is given
/// back once, by [`super::Rtio::release`].
#[derive(Debug, PartialEq, Eq)]
pub struct PoolBuf {
    start: usize,
    blocks: usize,
    len: usize,
}

impl PoolBuf {
    /// How many bytes of it hold something.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The first block, which with the block size says where it is in the pool's memory.
    pub fn first_block(&self) -> usize {
        self.start
    }

    pub(crate) fn set_len(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    pub(crate) fn capacity(&self, block_size: usize) -> usize {
        self.blocks * block_size
    }
}

/// `count` blocks of `block_size` bytes, tracked in `W` words of bits.
pub struct Pool<const W: usize> {
    blocks: Blocks<W>,
    block_size: usize,
}

impl<const W: usize> Pool<W> {
    pub const fn new(block_size: usize, count: usize) -> Self {
        Self {
            blocks: Blocks::new(count),
            block_size,
        }
    }

    pub const fn block_size(&self) -> usize {
        self.block_size
    }

    /// Bytes of memory the kernel has to provide behind it.
    pub const fn size(&self) -> usize {
        self.block_size * self.blocks.count()
    }

    /// As much as can be had of `max` bytes in one run, and at least `min`, as Zephyr's
    /// `rtio_sqe_rx_buf` does. `None` if not even `min` is free in one piece.
    pub fn grant(&mut self, min: usize, max: usize) -> Option<PoolBuf> {
        if self.block_size == 0 || max == 0 || min > max {
            return None;
        }
        let least = min.max(1).div_ceil(self.block_size);
        let most = max.div_ceil(self.block_size).min(self.blocks.count());
        (least..=most).rev().find_map(|blocks| {
            let start = self.blocks.alloc_contiguous(blocks).ok()?;
            Some(PoolBuf {
                start,
                blocks,
                len: (blocks * self.block_size).min(max),
            })
        })
    }

    /// Gives a grant back.
    pub fn release(&mut self, buf: PoolBuf) {
        // A grant only ever comes from here, and can't be copied, so it's out.
        let freed = self.blocks.free_contiguous(buf.start, buf.blocks);
        debug_assert!(freed.is_ok(), "a pool's grant was given back twice");
    }

    /// Where a grant is in the pool's memory, in bytes: an offset and a length.
    pub fn range(&self, buf: &PoolBuf) -> (usize, usize) {
        (buf.start * self.block_size, buf.len)
    }

    /// Blocks out now, and the most there have been.
    pub fn stats(&self) -> crate::mem_blocks::BlocksStats {
        self.blocks.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_is_as_much_of_the_most_as_fits_in_one_run() {
        let mut pool = Pool::<1>::new(16, 8);
        let a = pool.grant(1, 40).unwrap();
        assert_eq!((a.first_block(), a.len()), (0, 40));
        assert_eq!(pool.range(&a), (0, 40));
        // Five blocks left, so 100 bytes can only be 80, and that's still at least the 64 asked for.
        let b = pool.grant(64, 100).unwrap();
        assert_eq!((b.first_block(), b.len()), (3, 80));
        assert_eq!(pool.grant(1, 1), None);
        pool.release(a);
        let c = pool.grant(17, 64).unwrap();
        assert_eq!((c.first_block(), c.len()), (0, 48));
        assert_eq!(pool.stats().allocated, 8);
    }

    #[test]
    fn nothing_is_granted_below_the_least_asked_for() {
        let mut pool = Pool::<1>::new(8, 4);
        let _held = pool.grant(8, 8).unwrap();
        let _also = pool.grant(9, 16).unwrap();
        // One block is left, which is less than two.
        assert_eq!(pool.grant(9, 64), None);
        assert!(pool.grant(1, 64).is_some());
    }

    #[test]
    fn nonsense_is_refused() {
        let mut pool = Pool::<1>::new(8, 4);
        assert_eq!(pool.grant(0, 0), None);
        assert_eq!(pool.grant(9, 8), None);
        assert_eq!(Pool::<1>::new(0, 4).grant(1, 1), None);
    }
}
