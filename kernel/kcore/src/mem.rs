//! Memory regions, and what a thread in user mode may touch.
//!
//! Hardware protection differs a lot between architectures, but everything above the
//! drivers thinks in these regions. All addresses are identity mapped, so a region means
//! the same thing to the kernel and to every thread.

/// What user mode may do in a region. The kernel keeps full data access, apart from
/// code it loaded for user mode, which is read-only to it once mapped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    ReadExecute,
    ReadOnly,
    ReadWrite,
}

/// A range of memory user mode has access to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Region {
    pub start: usize,
    pub size: usize,
    pub access: Access,
}

impl Region {
    pub const fn new(start: usize, size: usize, access: Access) -> Self {
        Self { start, size, access }
    }

    /// One past the last byte, if that's representable.
    pub const fn end(&self) -> Option<usize> {
        self.start.checked_add(self.size)
    }

    fn overlaps(&self, other: &Region) -> bool {
        match (self.end(), other.end()) {
            (Some(a), Some(b)) => self.start < b && other.start < a,
            _ => true,
        }
    }
}

/// Why a region was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegionError {
    /// Empty, wrapping around the address space, or not aligned as the hardware needs.
    Malformed,
    /// It overlaps a different region of the set. The same region again is not an error.
    Overlap,
    /// The set is full, or the hardware has too few registers for it.
    TooMany,
}

/// A fixed-capacity set of non-overlapping regions.
#[derive(Clone, Copy)]
pub struct RegionSet<const N: usize> {
    regions: [Option<Region>; N],
}

impl<const N: usize> RegionSet<N> {
    pub const fn new() -> Self {
        Self { regions: [None; N] }
    }

    pub fn iter(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.iter().flatten().copied()
    }

    /// Copies the regions into `out`, returning how many there are.
    pub fn fill(&self, out: &mut [Region; N]) -> usize {
        let mut count = 0;
        for region in self.iter() {
            out[count] = region;
            count += 1;
        }
        count
    }

    pub fn add(&mut self, region: Region, granule: usize) -> Result<(), RegionError> {
        let aligned = region.start.is_multiple_of(granule) && region.size.is_multiple_of(granule);
        if region.size == 0 || region.end().is_none() || !aligned {
            return Err(RegionError::Malformed);
        }
        if self.iter().any(|r| r == region) {
            return Ok(());
        }
        if self.iter().any(|r| r.overlaps(&region)) {
            return Err(RegionError::Overlap);
        }
        let slot = self
            .regions
            .iter_mut()
            .find(|r| r.is_none())
            .ok_or(RegionError::TooMany)?;
        *slot = Some(region);
        Ok(())
    }

    /// Takes a region out again, returning whether it was there.
    pub fn remove(&mut self, region: Region) -> bool {
        match self.regions.iter_mut().find(|r| **r == Some(region)) {
            Some(slot) => {
                *slot = None;
                true
            }
            None => false,
        }
    }

    /// True if user mode may access every byte of `addr..addr + len`. A buffer may cross
    /// between adjacent regions, as long as each piece is allowed.
    pub fn allows(&self, addr: usize, len: usize, write: bool) -> bool {
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        let mut at = addr;
        while at < end {
            let hit = self.iter().find(|r| {
                r.start <= at && r.end().is_some_and(|e| at < e) && (!write || r.access == Access::ReadWrite)
            });
            match hit.and_then(|r| r.end()) {
                Some(region_end) => at = region_end,
                None => return false,
            }
        }
        // An empty buffer has no bytes to check, but a null one is still a mistake.
        len > 0 || addr != 0
    }
}

impl<const N: usize> Default for RegionSet<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Splits a range into naturally aligned power-of-two blocks, which is all an MPU can
/// describe with one register pair, using as few as it can.
pub fn pow2_blocks(start: usize, size: usize, min_block: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut at = start;
    let end = start.saturating_add(size);
    core::iter::from_fn(move || {
        if at >= end {
            return None;
        }
        let by_alignment = if at == 0 {
            1usize << (usize::BITS - 1)
        } else {
            1usize << at.trailing_zeros()
        };
        let remaining = end - at;
        let by_size = 1usize << (usize::BITS - 1 - remaining.leading_zeros());
        let block = by_alignment.min(by_size).max(min_block);
        let item = (at, block);
        at = at.saturating_add(block);
        Some(item)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const RW: Access = Access::ReadWrite;
    const RX: Access = Access::ReadExecute;

    fn set() -> RegionSet<4> {
        let mut s = RegionSet::new();
        s.add(Region::new(0x1000, 0x1000, RX), 0x1000).unwrap();
        s.add(Region::new(0x4000, 0x1000, RW), 0x1000).unwrap();
        s.add(Region::new(0x5000, 0x1000, RW), 0x1000).unwrap();
        s
    }

    #[test]
    fn malformed_regions_are_refused() {
        let mut s = RegionSet::<4>::new();
        for bad in [
            Region::new(0, 0, RW),
            Region::new(0x1001, 0x1000, RW),
            Region::new(0x1000, 0x1001, RW),
            Region::new(usize::MAX - 0xfff, 0x2000, RW),
        ] {
            assert_eq!(s.add(bad, 0x1000), Err(RegionError::Malformed), "{bad:?}");
        }
    }

    #[test]
    fn overlaps_are_refused_but_an_identical_region_is_fine() {
        let mut s = set();
        assert_eq!(
            s.add(Region::new(0x1800 & !0xfff, 0x1000, RW), 0x1000),
            Err(RegionError::Overlap)
        );
        assert_eq!(s.add(Region::new(0, 0x2000, RW), 0x1000), Err(RegionError::Overlap));
        assert_eq!(s.add(Region::new(0x1000, 0x1000, RX), 0x1000), Ok(()));
        assert_eq!(s.iter().count(), 3);
    }

    #[test]
    fn a_full_set_says_so() {
        let mut s = set();
        s.add(Region::new(0x8000, 0x1000, RW), 0x1000).unwrap();
        assert_eq!(
            s.add(Region::new(0x9000, 0x1000, RW), 0x1000),
            Err(RegionError::TooMany)
        );
    }

    // verifies: HRM-MPU-006
    #[test]
    fn buffers_must_lie_inside_allowed_memory() {
        let s = set();
        assert!(s.allows(0x1000, 0x1000, false));
        assert!(!s.allows(0x1000, 0x1001, false), "runs off the end");
        assert!(!s.allows(0xfff, 2, false), "starts before");
        assert!(!s.allows(0x3000, 1, false), "nowhere near");
        assert!(!s.allows(usize::MAX, 2, false), "wraps");
        assert!(!s.allows(0x1000, usize::MAX, false), "wraps");
    }

    // verifies: HRM-MPU-006
    #[test]
    fn writing_needs_a_writable_region() {
        let s = set();
        assert!(!s.allows(0x1000, 4, true));
        assert!(s.allows(0x4000, 4, true));
    }

    // verifies: HRM-MPU-006
    #[test]
    fn a_buffer_may_cross_adjacent_regions_but_not_a_hole() {
        let s = set();
        assert!(s.allows(0x4ff0, 0x20, true));
        assert!(!s.allows(0x1ff0, 0x20, false));
    }

    // verifies: HRM-MPU-006
    #[test]
    fn empty_buffers_are_harmless_unless_null() {
        let s = set();
        assert!(s.allows(0x9999, 0, true));
        assert!(!s.allows(0, 0, false));
    }

    // verifies: HRM-MPU-006
    #[test]
    fn a_removed_region_no_longer_allows_anything() {
        let mut s = set();
        assert!(s.remove(Region::new(0x4000, 0x1000, RW)));
        assert!(!s.allows(0x4000, 1, false));
        assert!(!s.remove(Region::new(0x4000, 0x1000, RW)));
    }

    fn blocks(start: usize, size: usize) -> Vec<(usize, usize)> {
        pow2_blocks(start, size, 32).collect()
    }

    #[test]
    fn an_aligned_power_of_two_range_is_one_block() {
        assert_eq!(blocks(0x8000, 0x8000), [(0x8000, 0x8000)]);
        assert_eq!(blocks(0, 0x40_0000), [(0, 0x40_0000)]);
    }

    #[test]
    fn blocks_are_aligned_and_cover_exactly_the_range() {
        let mut seed = 0x1234_5678_u64;
        for _ in 0..2_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let start = ((seed >> 8) as usize & 0xff_ffff) & !0xfff;
            let size = (((seed >> 40) as usize & 0xff) + 1) * 0x1000;
            let mut at = start;
            for (block, length) in pow2_blocks(start, size, 32) {
                assert_eq!(block, at);
                assert!(length.is_power_of_two());
                assert!(block.is_multiple_of(length), "{block:#x} {length:#x}");
                at += length;
            }
            assert_eq!(at, start + size);
        }
    }

    #[test]
    fn an_unaligned_range_uses_several_blocks_small_at_the_ends() {
        assert_eq!(blocks(0x3000, 0x3000), [(0x3000, 0x1000), (0x4000, 0x2000)]);
    }
}
