//! Walking a stack by its frame records, Zephyr's `arch_stack_walk`, with no memory in sight: the kernel
//! says how to read a word and where a stack can be, and this says where to stop.
//!
//! Each architecture keeps a frame pointer pointing near a record of the caller's frame pointer and the
//! return address. AArch64 and x86-64 point at the record itself, the caller's frame pointer first; RISC-V's
//! s0 points just above it, at the frame's top, with the return address the word below and the caller's s0
//! the one below that. A walk ends at a frame pointer that's null, unaligned or outside the stack, at one
//! that isn't above the last (stacks grow down, so callers' frames are higher), at a null return address, or
//! after a limit, whichever is first: memory a broken stack points at is never read.

/// Where a frame's record is, relative to its frame pointer, in bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    /// The caller's frame pointer.
    pub previous: isize,
    /// The return address into the caller.
    pub ret: isize,
}

impl Layout {
    /// AArch64's x29 and x86-64's rbp: the record is at the frame pointer.
    pub const RECORD_AT_FP: Self = Self {
        previous: 0,
        ret: size_of::<usize>() as isize,
    };
    /// RISC-V's s0, which is the frame's top: the return address just below, the caller's s0 below that.
    pub const RECORD_BELOW_FP: Self = Self {
        previous: -2 * size_of::<usize>() as isize,
        ret: -(size_of::<usize>() as isize),
    };
}

/// Where a walk may read: the current thread's stack, `guard..top`, whose first part up to `usable` is a guard
/// that faults, and the image's RAM, `ram`, where the interrupt stacks are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bounds {
    pub guard: usize,
    pub usable: usize,
    pub top: usize,
    pub ram: (usize, usize),
}

impl Bounds {
    /// Whether the word at `address` can be read: in the thread's usable stack, wherever that is, or else in
    /// RAM, but never in the thread's guard.
    pub fn readable(&self, address: usize) -> bool {
        let Some(last) = address.checked_add(size_of::<usize>()) else {
            return false;
        };
        if address >= self.usable && last <= self.top {
            return true;
        }
        if last > self.guard && address < self.usable {
            return false;
        }
        address >= self.ram.0 && last <= self.ram.1
    }
}

/// Walks from `fp`, calling `frame` with each return address in turn, until `frame` says no or the walk
/// ends. `stack` says whether a word's address can be read as part of the stack. Says how many frames
/// there were.
pub fn walk(
    fp: usize,
    layout: Layout,
    max_frames: usize,
    stack: impl Fn(usize) -> bool,
    read: impl Fn(usize) -> usize,
    mut frame: impl FnMut(usize) -> bool,
) -> usize {
    let word = size_of::<usize>();
    let mut fp = fp;
    let mut frames = 0;
    while frames < max_frames {
        if fp == 0 || !fp.is_multiple_of(word) {
            break;
        }
        let (Some(previous_at), Some(ret_at)) = (
            fp.checked_add_signed(layout.previous),
            fp.checked_add_signed(layout.ret),
        ) else {
            break;
        };
        if !stack(previous_at) || !stack(ret_at) {
            break;
        }
        let ret = read(ret_at);
        if ret == 0 {
            break;
        }
        frames += 1;
        if !frame(ret) {
            break;
        }
        let previous = read(previous_at);
        // Callers' frames are above: anything else is a loop, or nonsense.
        if previous <= fp {
            break;
        }
        fp = previous;
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    const BASE: usize = 0x1000;
    const TOP: usize = 0x2000;

    /// A stack of frames at these frame pointers, each with return address `0xa000 + i`, linked upwards.
    fn stack(layout: Layout, fps: &[usize]) -> BTreeMap<usize, usize> {
        let mut memory = BTreeMap::new();
        for (i, &fp) in fps.iter().enumerate() {
            let previous = fps.get(i + 1).copied().unwrap_or(0);
            memory.insert(fp.wrapping_add_signed(layout.previous), previous);
            memory.insert(fp.wrapping_add_signed(layout.ret), 0xa000 + i);
        }
        memory
    }

    fn run(layout: Layout, memory: &BTreeMap<usize, usize>, fp: usize, max: usize) -> Vec<usize> {
        let mut seen = Vec::new();
        walk(
            fp,
            layout,
            max,
            |at| (BASE..TOP).contains(&at),
            |at| {
                assert!((BASE..TOP).contains(&at), "read {at:#x}, off the stack");
                *memory.get(&at).unwrap_or(&0)
            },
            |ret| {
                seen.push(ret);
                true
            },
        );
        seen
    }

    #[test]
    fn a_thread_stack_outside_ram_counts_and_its_guard_never_does() {
        let bounds = Bounds {
            guard: 0x1000,
            usable: 0x1100,
            top: 0x2000,
            ram: (0x0800, 0x4000),
        };
        assert!(bounds.readable(0x1100));
        assert!(bounds.readable(0x1ff8));
        // The guard, though it's in RAM, and a word reaching into it.
        assert!(!bounds.readable(0x1000));
        assert!(!bounds.readable(0x10f8));
        assert!(!bounds.readable(0x0ffc));
        // RAM around it.
        assert!(bounds.readable(0x0ff0));
        assert!(bounds.readable(0x3ff8));
        assert!(!bounds.readable(0x4000));
        assert!(!bounds.readable(usize::MAX - 3));
        // A mapped stack, outside RAM.
        let mapped = Bounds {
            guard: 0x8000_0000,
            usable: 0x8000_1000,
            top: 0x8000_5000,
            ram: (0x0800, 0x4000),
        };
        assert!(mapped.readable(0x8000_4000));
        assert!(!mapped.readable(0x8000_0800));
        assert!(!mapped.readable(0x9000_0000));
    }

    #[test]
    fn every_frame_is_found_in_order_on_both_layouts() {
        for layout in [Layout::RECORD_AT_FP, Layout::RECORD_BELOW_FP] {
            let fps = [0x1100, 0x1180, 0x1400, 0x1f00];
            let memory = stack(layout, &fps);
            assert_eq!(run(layout, &memory, fps[0], 32), [0xa000, 0xa001, 0xa002, 0xa003]);
        }
    }

    #[test]
    fn a_walk_ends_at_a_loop_a_bad_pointer_or_the_limit() {
        let layout = Layout::RECORD_AT_FP;
        // A frame pointing at itself, or below.
        let mut memory = stack(layout, &[0x1100, 0x1180]);
        memory.insert(0x1180, 0x1100);
        assert_eq!(run(layout, &memory, 0x1100, 32), [0xa000, 0xa001]);
        memory.insert(0x1180, 0x1180);
        assert_eq!(run(layout, &memory, 0x1100, 32), [0xa000, 0xa001]);
        // Outside the stack, unaligned, or null: nothing outside is ever read.
        let memory = stack(layout, &[0x1100, 0x5000]);
        assert_eq!(run(layout, &memory, 0x1100, 32), [0xa000]);
        let memory = stack(layout, &[0x1100, 0x1183]);
        assert_eq!(run(layout, &memory, 0x1100, 32), [0xa000]);
        assert_eq!(run(layout, &memory, 0, 32), []);
        // The record's top word just past the stack's end.
        assert_eq!(run(layout, &stack(layout, &[TOP - 8]), TOP - 8, 32), []);
        // The limit.
        let fps: Vec<usize> = (0..20).map(|i| 0x1100 + 0x40 * i).collect();
        let memory = stack(layout, &fps);
        assert_eq!(run(layout, &memory, fps[0], 5).len(), 5);
        assert_eq!(run(layout, &memory, fps[0], 32).len(), 20);
    }

    #[test]
    fn a_null_return_address_ends_it_and_the_caller_can_stop_it() {
        let layout = Layout::RECORD_BELOW_FP;
        let mut memory = stack(layout, &[0x1100, 0x1200, 0x1300]);
        memory.insert(0x1200 - 8, 0);
        assert_eq!(run(layout, &memory, 0x1100, 32), [0xa000]);
        let memory = stack(layout, &[0x1100, 0x1200, 0x1300]);
        let mut seen = 0;
        let frames = walk(
            0x1100,
            layout,
            32,
            |at| (BASE..TOP).contains(&at),
            |at| memory[&at],
            |_| {
                seen += 1;
                seen < 2
            },
        );
        assert_eq!((frames, seen), (2, 2));
    }
}
